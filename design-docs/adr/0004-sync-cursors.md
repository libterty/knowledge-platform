# ADR 0004: Cursors per binding, committed with ingest

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #6](https://github.com/libterty/knowledge-platform/issues/6) · [Synchronization](../02-github.md#synchronization)

## English

**Status:** Accepted (owner decisions of 2027-01-02 on #6) · **Date:** 2027-01-02 · **Implemented in:** migration 0009, `POST /v1/checkpoint` and the `checkpoint` field of ingest (first slice of #6); cursors roll back with a restore (item 6, owner sign-off of 2027-01-02 on #6)

### Context

A connector reads its source in pages and sends each page as an ingest batch. After a crash it has to know where to resume, and a second connector instance, or a retry whose answer was lost, must not move the position twice or skip a page. [Synchronization](../02-github.md#synchronization) step 3 says: "Commit the revision, derived-work outbox and checkpoint together. Retrying a page after a crash must produce the same state. A checkpoint records ingestion progress only."

### Decision

1. **One cursor per binding, stored by the service.** `sync_cursors(binding_id, repository_id, seq, position, updated_at)`. A binding with no row has never been advanced (seq 0). The connector keeps no authority of its own: after a restart it reads the cursor with `POST /v1/checkpoint` (its own binding only, connector role only).
2. **Advanced in the same transaction as the batch.** An ingest request may carry `checkpoint: {after, advance_to?}`. With `advance_to` the service writes the items and then sets `seq = after + 1` and `position = advance_to` as the last statement before the commit, so a failure of the cursor write rolls the items back and a failure of an item leaves the cursor where it was. Without `advance_to` the request is a fence check only (an intermediate batch of a page).
3. **Optimistic fence.** `after` is the `seq` the connector last read. The service takes a lock per binding and then locks the cursor row (after the repository's shared lock, before the first item: that order, always) and compares. A mismatch is `409 conflict` without `item`, and nothing is written, not even the items that would have been unchanged. Two writers that send the same `after` give one `200` and one `409`. A binding with no row has no row to lock, so the per-binding advisory lock (its own key space) does it: every request that carries a checkpoint, a fence-only one too, waits there, and the insert at the end is a second line of defence that rolls a loser back. A revoked binding is answered `403` before the cursor is looked at, on ingest and on `POST /v1/checkpoint` alike: the position is written by the connector and may carry source information, and a revocation covers what is derived from the binding.
4. **The position is opaque.** 1 to 1024 bytes of text. The service stores it and returns it unchanged; it never parses, orders or logs it.
5. **The response proves it.** A response to a request with a checkpoint carries `checkpoint: {seq, position?}`. An older server ignores the unknown request field and writes the items unfenced and answers without one, so a connector must stop when the response lacks it. The error code `conflict` is reused, so the closed set of codes does not change.
6. **Restore (owner sign-off of 2027-01-02 on #6).** The cursor table is part of the database and is rolled back by a restore, and that is the decision: replay is idempotent, so a connector resumes from the older cursor and sends pages again; the ledger is replayed first ([ADR 0003](0003-permission-and-revocation.md)), so evidence of revoked objects is written revoked at once. Keeping cursors out of the restore was rejected: it would skip the pages whose items the restore lost. A restore also renumbers: the restored row may say `seq` 5 for one position while the live service had already issued `seq` 5 for another, so one `seq` can stand for two positions, and a connector uses it only as the fence of the row it reads now, never as the name of a position.
7. **Publishing is the operator's.** No webhook is received by `kb-api`, and the cursor does not publish anything: after a connector finishes, the operator asks for a rebuild. The rebuild records each binding's cursor with the generation and fixes its end exactly, so the cursor and the batches agree ([ADR 0005](0005-exact-snapshot-cutoff.md)).

### Consequences

- A lost response is safe: the resend is refused as `409`, the connector reads the cursor, finds its own position and goes on. A test runs the same fixed event log in order, with every event twice and in a seeded random order, and compares the state after a rebuild.
- The cursor records ingestion progress and nothing about permissions. A revocation does not touch it, and a permission recheck is not a reason to advance it.
- Concurrent batches of one binding that carry a checkpoint run one after the other from the first statement on; batches without one are not fenced and are not slowed down.
- A request with a checkpoint waits for the one in front of it on the same binding, for as long as that batch takes. The lock is per binding, so other bindings and requests without a checkpoint do not wait.
- Rolling back to a server older than migration 0009 removes the fence without any error; see [operations](../operations.md#migrations-are-forward-only).
- A cursor is not deleted without DDL: DELETE and TRUNCATE are refused for every role, and only disabling the trigger gets past that, so a connector is not made to read a whole source again by accident.

## 繁體中文

**狀態：** 已採用（owner 在 #6 於 2027-01-02 的決定） · **日期：** 2027-01-02 · **實作：** migration 0009、`POST /v1/checkpoint` 和匯入的 `checkpoint` 欄位（#6 的第一個切片）；還原時游標跟著倒退（第 6 點，owner 於 2027-01-02 在 #6 簽核）

### 背景

connector 分頁讀取來源，每一頁送成一個匯入批次。當機後它要知道從哪裡接續；第二個 connector 行程，或回應遺失後的重送，不能讓位置前進兩次或漏掉一頁。[同步](../02-github.md#synchronization)第 3 步寫的是：「把版本、衍生工作的 outbox 和檢查點放在同一個提交裡。當機後重送一頁，必須得到同樣的狀態。檢查點只記錄匯入進度。」

### 決策

1. **每個 binding 一個游標，由服務保存。** `sync_cursors(binding_id, repository_id, seq, position, updated_at)`。沒有資料列的 binding 表示從沒前進過（seq 0）。connector 自己不保有依據：重啟後用 `POST /v1/checkpoint` 讀游標（只能讀自己的 binding，只有 connector 角色能呼叫）。
2. **和批次在同一個交易裡前進。** 匯入請求可以帶 `checkpoint: {after, advance_to?}`。有 `advance_to` 時，服務先寫項目，最後一個語句才設 `seq = after + 1` 和 `position = advance_to`，然後提交。游標寫入失敗，項目會一起回滾；某個項目失敗，游標維持原樣。沒有 `advance_to` 時只檢查柵欄（一頁裡的中間批次）。
3. **樂觀柵欄。** `after` 是 connector 上次讀到的 `seq`。服務先取這個 binding 的鎖，再鎖住游標那一列（順序永遠是 repo 的共用鎖、binding 的鎖、那一列，都在第一個項目之前）再比對。不相符回 `409 conflict`，不帶 `item`，什麼都不寫，連本來會是 `unchanged` 的項目也不寫。兩個寫入者送同一個 `after`，結果是一個 `200`、一個 `409`。沒有資料列的 binding 沒有列可鎖，改由每個 binding 的 advisory lock（自己的鍵空間）負責：只要請求帶 checkpoint，只檢查柵欄的也一樣，都在這裡排隊；最後的 insert 是第二道防線，輸的交易回滾。已撤銷的 binding 先回 `403`，不會去看游標，匯入和 `POST /v1/checkpoint` 都一樣：position 是 connector 寫的，可能帶著來源資訊，而撤權涵蓋從這個 binding 衍生的內容。
4. **position 是不透明字串。** 1 到 1024 個位元組的文字。服務原樣存、原樣回傳，不解析、不排序、不寫進 log。
5. **回應就是證明。** 帶 checkpoint 的請求，回應會帶 `checkpoint: {seq, position?}`。舊版伺服器會忽略不認得的請求欄位，不加柵欄就寫入項目，回應也沒有這個欄位，所以 connector 看到回應沒有它就必須停下來。錯誤碼沿用 `conflict`，封閉的錯誤碼集合不變。
6. **還原（owner 於 2027-01-02 在 #6 簽核）。** 游標表在資料庫裡，還原會一起倒退，這就是決定的做法：重播是冪等的，所以 connector 從較舊的游標接續，重送那幾頁；撤權紀錄先重播（[ADR 0003](0003-permission-and-revocation.md)），所以已撤銷物件的證據一寫入就是已撤銷。不採用讓游標不跟著還原的做法，因為那會跳過還原時遺失項目的那幾頁。還原也會讓編號對不上：還原後的那一列可能把 `seq` 5 對到某個位置，而正式環境早已把 `seq` 5 發給另一個位置，所以同一個 `seq` 可能代表兩個位置。connector 只能把 `seq` 當成它當下讀到的那一列的柵欄，不能拿它當位置的名字。
7. **發布由維運人員觸發。** `kb-api` 不接 webhook，游標也不會發布任何東西：connector 跑完之後，由維運人員要求重建。重建會把每個 binding 的游標和世代一起記下來，並且確切地固定世代的截止點，所以游標和批次一定一致（[ADR 0005](0005-exact-snapshot-cutoff.md#繁體中文)）。

### 影響

- 回應遺失是安全的：重送會被 `409` 擋下，connector 讀游標，確認位置是自己剛送的那個，再往下走。測試把同一份固定的事件紀錄依序、每筆送兩次、依固定種子打亂順序各套一遍，重建之後比較狀態。
- 游標只記匯入進度，不記任何權限。撤權不會動它，權限重新檢查也不是讓它前進的理由。
- 同一個 binding 帶 checkpoint 的批次，從第一個語句起就一個接一個執行；沒帶的批次不受柵欄限制，也不會變慢。
- 帶 checkpoint 的請求，要等同一個 binding 前面那一個做完，等多久取決於那個批次要多久。鎖是每個 binding 一個，所以其他 binding 和沒帶 checkpoint 的請求都不用等。
- 退回比 migration 0009 更舊的伺服器，柵欄就會消失，而且不會有任何錯誤；見[維運](../operations.md#migration-只能往前)。
- 游標沒有 DDL 就刪不掉：任何角色的 DELETE 和 TRUNCATE 都會被擋下，只有停用 trigger 才能繞過，所以不會不小心讓 connector 重讀整個來源。
