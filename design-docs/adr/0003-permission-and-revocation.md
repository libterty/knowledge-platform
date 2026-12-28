# ADR 0003: Check permission before retrieval and before sharing; revoke through a ledger

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2) · [Issue #3](https://github.com/libterty/knowledge-platform/issues/3)

## English

**Status:** Accepted · **Date:** 2026-12-28 · **Implemented in:** #49 (two checks), #50 (revocation); the backup rule (item 6) is decided and not implemented

### Context

A query answer flows on to other clients, and a model counts as a recipient. A check at the entrance only is not enough: permissions can change while a query runs, and a revoked source must stay gone from everything built from it, including search entries, relation edges and candidates. Source content is data and may contain text that reads like an instruction.

### Decision

1. **Check before retrieval.** The client's role must fit the endpoint. A reader's repository must be the one it is bound to, in its tenant; a repository of another tenant, one it is not bound to and one that does not exist all give the same `404`. The request's purpose and audience must be in the client's lists (`403 unsupported_audience`; an empty list allows nothing). The SQL then applies the tenant, the binding's purposes, the time window, retention, the permission age (`max_permission_age_seconds`) and the revocation filter. Evidence with no permission check is not visible.
2. **Check again before sharing.** Just before the answer is built, the service re-reads the permission state with a fresh clock and drops items that no longer pass (gap `permission_unverified`). It then applies the sharing rules: `restricted`, `unknown` or unrecognized sensitivity gets a locator only; with no recipient listed, no excerpt is shared; a model recipient gets an excerpt only when the binding allows external models and lists the model's region; a recipient whose type is not `person` is treated as a model and follows the model rule. An answer only ever loses items between the two checks.
3. **Guard the answer with a policy epoch.** Each repository has a `policy_epoch`, raised by one with each revocation and only by the trigger on `revocations`. A query reads it before its first read and again as its last statement. If it moved, the query drops every item and answers with the gap `policy_changed`.
4. **Revoke through an append-only ledger.** A policy client calls `POST /v1/revoke` for a binding or one object. In one transaction the service appends a row to `revocations` (which takes the next epoch), walks the lineage in `evidence_basis` down from what was named, adds every piece of evidence it reaches to `revoked_evidence`, and queues one `purge` job each. Every read filters on `revoked_evidence`, also a replay with `as_of`, so the revocation is in force at commit.
   - An object revocation covers every revision of the object in that binding, including revisions written later.
   - A revoked binding accepts no more ingest (`403`). New evidence that a revocation already covers, through its object or its basis, is written and revoked in the same transaction.
   - `effective_at` is recorded, not scheduled. More than 60 seconds ahead of the database clock is refused.
   - Ingest, indexing and relation writes take a shared advisory lock on the repository and a revocation takes the exclusive one, so a write in flight finishes before the lineage walk and a later write sees the revocation.
5. **Purge derived content through one function.** `purge_evidence(id)` runs with its owner's rights, `kb_worker` is the only application role that may execute it, and it acts only when the ID is in `revoked_evidence`. It deletes the search entry, relations, relation candidates and claim sets, and sets the body to `NULL`. The evidence row stays, because the ledger and the lineage point at it. `revocations`, `revoked_evidence` and `evidence_basis` refuse `UPDATE`, `DELETE` and `TRUNCATE` from every role, the owner included.
6. **Keep the ledger out of data backups (decision C10).** A restore must not bring back revoked content or drop ledger entries made after the backup. Restore in quarantine, replay the current ledger, recheck every binding's permissions against its source, then serve. If the ledger's completeness since the backup cannot be confirmed, the restored data stays quarantined. This is a deployment procedure; see [operations](../operations.md#backup-and-restore).

### Consequences

- A revocation that commits while a query runs costs that query its whole answer. Retrying gives a correct one.
- Revocation is immediate for reads. Content is deleted later by the worker; until the purge job is done, a revoked body is still in the database, unreadable through the API.
- The policy epoch is per repository, not per source object or scope. Any revocation in a repository invalidates every query in flight there.
- The append-only triggers stop accidents. The table owner can still disable a trigger, so they do not stop a hostile owner.
- Item 6 is not implemented: the ledger lives in the same database as the data, and a plain restore of an older backup resurrects revoked content. Until it is, the manual procedure in [operations](../operations.md#backup-and-restore) applies.
- The lineage walk holds the exclusive lock, so ingest and indexing of that repository wait for it. #50 measured it once on local PostgreSQL 17 (debug build, about 10k evidence): a 10,000-deep chain took about 0.65 s and a 1 → 5,000 fan-out about 0.33 s. Production cost is unmeasured.
- There is no cache yet. When one is added, its key must include the snapshot, the policy epoch, the principal (or a digest of its effective permissions), the purpose and the audience ([Isolation](../01-foundations.md#isolation)).

## 繁體中文

**狀態：** 已採用 · **日期：** 2026-12-28 · **實作：** #49（兩次檢查）、#50（撤權）；備份規則（第 6 點）已決定，尚未實作

### 背景

查詢結果會再轉給其他使用端，模型也算收件者。只在入口檢查一次不夠：查詢進行中權限可能改變；來源撤權之後，從它衍生的東西也要一併消失，包括搜尋索引、關係邊和候選邊。來源內容是資料，裡面可能有看起來像指令的文字。

### 決策

1. **檢索前檢查。** 用戶端的角色要符合端點。reader 查的 repo 必須是它綁定的那一個，而且在同一個租戶內；別的租戶的 repo、沒綁定的 repo、不存在的 repo，一律回同樣的 `404`。請求的用途和收件對象都要在用戶端的清單裡（不符回 `403 unsupported_audience`，清單空白代表全部不允許）。接著由 SQL 套用租戶、binding 的用途、時間範圍、保存期限、權限有效期（`max_permission_age_seconds`）和撤權過濾。沒有權限檢查紀錄的證據看不到。
2. **分享前再檢查一次。** 組回應之前，服務用新的時間重讀權限狀態，不再符合的項目拿掉（缺口 `permission_unverified`）。然後套用分享規則：敏感等級是 `restricted`、`unknown` 或不認得的，只給出處連結；沒列收件者就不給摘錄；收件者是模型時，binding 要允許外部模型、也列了該模型的區域，才給摘錄；類型不是 `person` 的收件者一律當成模型，照模型的規則處理。兩次檢查之間，結果只會變少，不會變多。
3. **用 policy epoch 保護結果。** 每個 repo 有一個 `policy_epoch`，每次撤權加一，而且只有 `revocations` 上的 trigger 能改。查詢在第一次讀取前讀一次，最後一個語句再讀一次。數字變了，就丟掉全部項目，回應缺口 `policy_changed`。
4. **透過只能新增的紀錄撤權。** policy 用戶端呼叫 `POST /v1/revoke`，撤銷一個 binding 或一個物件。服務在同一個交易裡：在 `revocations` 新增一列（同時取得下一個 epoch），從指定的對象沿著 `evidence_basis` 往下找出所有衍生證據，全部加進 `revoked_evidence`，每筆排一個 `purge` 工作。所有讀取都會過濾 `revoked_evidence`，帶 `as_of` 重播也一樣，所以交易提交時撤權就生效。
   - 撤銷物件時，涵蓋該 binding 裡這個物件的所有版本，之後才寫入的版本也算。
   - 已撤銷的 binding 不再接受匯入（`403`）。新證據如果已經在撤權範圍內（物件已撤銷，或衍生來源已撤銷），會在同一個交易裡寫入並立即撤銷。
   - `effective_at` 只做紀錄，不會排程。比資料庫時間晚超過 60 秒就拒絕。
   - 匯入、建索引和寫入關係邊時取 repo 的共用 advisory lock，撤權取獨占的，所以進行中的寫入會先完成，再開始找衍生證據；之後的寫入則看得到這次撤權。
5. **衍生內容統一由一個函式清除。** `purge_evidence(id)` 以擁有者的權限執行，應用程式角色中只有 `kb_worker` 能呼叫，而且 ID 要在 `revoked_evidence` 裡才會動作。它刪除搜尋索引、關係邊、候選邊和宣告集合，並把內文設成 `NULL`。證據那一列保留，因為撤權紀錄和衍生關係都指向它。`revocations`、`revoked_evidence`、`evidence_basis` 對所有角色（包括 owner）都拒絕 `UPDATE`、`DELETE`、`TRUNCATE`。
6. **撤權紀錄不跟資料一起備份（決策 C10）。** 還原不能讓已撤銷的內容回來，也不能丟掉備份之後新增的撤權紀錄。做法是：先在隔離狀態下還原，重播目前的撤權紀錄，逐一向來源重新確認每個 binding 的權限，之後才開放查詢。如果無法確認備份之後的撤權紀錄是完整的，還原的資料就一直保持隔離。這是部署程序，見[維運](../operations.md#備份與還原)。

### 影響

- 查詢進行中有撤權提交，這次查詢的結果就整批作廢，重試即可拿到正確結果。
- 撤權對讀取立即生效，內容則由 worker 之後刪除。purge 工作完成前，已撤銷的內文還在資料庫裡，只是透過 API 讀不到。
- policy epoch 以 repo 為單位，不是以來源物件或範圍為單位。repo 裡只要有一次撤權，都會讓該 repo 正在進行的查詢作廢。
- 只能新增的 trigger 防的是失誤。資料表擁有者仍然可以停用 trigger，所以擋不住有惡意的 owner。
- 第 6 點還沒實作：撤權紀錄和資料放在同一個資料庫，直接還原舊備份會讓已撤銷的內容回來。實作之前，依[維運](../operations.md#備份與還原)的手動程序處理。
- 尋找衍生證據時會持有獨占鎖，同一個 repo 的匯入和索引都要等。#50 在本機 PostgreSQL 17 量過一次（debug build，約 1 萬筆證據）：深度 10,000 的鏈約 0.65 秒，一筆衍生出 5,000 筆約 0.33 秒。正式環境的成本還沒量過。
- 目前沒有快取。之後加快取時，快取鍵要包含快照、policy epoch、使用者（或其有效權限的摘要）、用途和收件對象（[隔離](../01-foundations.md#isolation)）。
