# ADR 0006: Delete tombstones

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #148](https://github.com/libterty/knowledge-platform/issues/148) · [Issue #6](https://github.com/libterty/knowledge-platform/issues/6) · [ADR 0003](0003-permission-and-revocation.md) · [ADR 0004](0004-sync-cursors.md)

## English

**Status:** Accepted (owner decision of 2027-01-02 on #6: deletion is a tombstone operation, re-grant needs a fresh ingest) · **Date:** 2027-01-02 · **Implemented in:** migration 0012, `db/delete.rs`, the `deletes` of ingest (slice 5 of #6)

### Context

A source object can disappear: an issue is deleted, a page is removed. The knowledge base must stop serving it and what was derived from it, and must not bring it back when a late or replayed older write arrives. It must also read a recreated object again. A revocation is the wrong tool for that: it is never undone, and an object revocation covers every later revision.

### Decision

1. **A delete is an ingest operation.** An ingest request may carry `deletes: [{binding, source, object, observed_at}]` next to `items`. `object` is `{type, native_id, fragment?}`, no revision: it names the item, not one of its revisions. The deletes are applied first, then the items, in one transaction, under the same checkpoint fence as the items. A batch may hold deletes only (`items: []`). Items and deletes together number 1 to 100.
2. **The same path as a revocation, recorded as `deleted`.** Each effective delete appends a row to the revocation ledger (target `delete`, reason `deleted`, no revision; migration 0012) and takes the next policy epoch, so a query that was running drops its answer. Then the lineage walk of a revocation (`revoke::REVOKE_SQL`) marks the matching evidence and everything built from it in `revoked_evidence` and queues a `purge` job for each. Reads already exclude `revoked_evidence`, so the delete is in force at the commit; the worker's `purge_evidence` deletes the body, search entry, relations, candidates and claim sets. Nothing in that path was changed for revocations, and the ledger stays append-only.
3. **The ordering rule.** A delete covers the revisions of the object that the connector **retrieved at or before `observed_at`**, and nothing retrieved after it. `observed_at` is when the connector saw the object gone, and `retrieved_at` is when it read a revision; both are the connector's own timestamps, to the second. The rule is evaluated both ways:
   - when the delete arrives, for the evidence already stored (`retrieved_at <= observed_at`, and what was built from it);
   - when a write arrives, against the deletes already in the ledger (`revoke_if_covered`: a delete of the object at or after the item's `retrieved_at` covers it, and it is stored as deleted at once, as for a revocation).
   It compares the connector's times and not the order of arrival, so a delete, a late older write and a recreate give the same state in any order; the replay and shuffle tests check it. A read at exactly `observed_at` counts as before the delete (it fails closed). `observed_at` may be at most 60 seconds ahead of the database clock, and so may `retrieved_at` and `acl_checked_at` (`400` beyond it). Without the cap on `retrieved_at`, a revision written with a fast clock would be dated after any later delete and survive it.
4. **A recreate is a new revision.** A revision retrieved after `observed_at` is new evidence under a new evidence ID that no ledger row covers, so it reads. Nothing is taken out of `revoked_evidence`, and a revocation is still never undone: a later revision of an object that was revoked before is still revoked, delete or not. A delete does not lift an earlier revocation.
5. **A stored identity is never rewritten.** The same object and revision sent again after a delete is `unchanged` and stays deleted, even with a later `retrieved_at`: evidence rows are immutable. A recreate needs a revision the service has not stored. A connector whose revisions can repeat (a counter that restarts, a constant) must add something that differs, such as the time of the recreate, to the revision. The same holds for a revision read in the same second as the delete was seen: it counts as before the delete (fail closed), is stored deleted, and stays unreadable until a new revision arrives.
6. **Idempotent by time.** A delete of an object at a time that an earlier delete of the same object (or of the whole object, for a fragment) already reaches, adds no row for the repeat. It still walks what that row covers: evidence of the object retrieved at or before the row's time that is not marked yet (a `kb-api` older than 0012 stores such a write live) is marked and purged, the repeat takes an epoch through a ledger row of the same object and time, and the answer is `deleted`. Only when nothing new is covered is it `unchanged` and writes nothing, so a plain replay does not grow the ledger and leaves the epoch alone. A delete at a later time is a new row.
7. **The exclusive lock.** A batch with a delete takes the repository's exclusive advisory lock, as a revocation does, and a batch without one keeps the shared lock. A delete walks the evidence that exists, and a write in flight that it could not see would otherwise be stored live beside a delete that covers it. A test races six older revisions against a delete and fails without the lock.
8. **Scope of a delete.** The connector's own binding and source only (the same check as an item, `403` otherwise). Derived evidence follows through the lineage whatever its own `retrieved_at`. Without a fragment a delete covers the object and every fragment of it; with one, only that fragment.
9. **The response proves it.** A request with `deletes` is answered with `deletes: [{status}]`, one per delete in order, `deleted` or `unchanged`. A server older than this field ignores the request field and answers without it, so a connector that sent deletes must stop when the response has none, as for `checkpoint`. The older server (one that knows `checkpoint` but not `deletes`) has already written the items and advanced the cursor to the end of the page, and dropped the deletes. After the service is upgraded the connector must therefore send the same deletes again, with the new `after` read from `POST /v1/checkpoint`, before it goes on: a resend is safe, because a delete is idempotent by time. Operators start the new `kb-api` before connectors send deletes ([operations](../operations.md#migrations-are-forward-only)).

### Alternatives

- **Order by the checkpoint `seq`.** The cursor orders the batches a connector sent, not the events of the source, and it does not exist for a request without a checkpoint. A late replay of an older page carries a newer `seq` than the delete it follows, so it could not tell old from new.
- **Order by arrival (last write wins).** A late older write would bring the object back: the case the issue rules out. It also makes the state depend on the order of requests.
- **Order by revision.** Revisions of non-code objects are the provider's own opaque text; the service cannot compare them.
- **A separate `tombstones` table.** The ledger already has the epoch, the append-only guarantee, the binding and repository keys and the reads of every writer. A second table would need all of them again and a second lookup in each place that asks whether something is revoked.
- **Make the evidence row live again on a recreate of the same revision.** Evidence rows are never rewritten (a reader or a snapshot may have seen the digest), and the purge is final.

### Consequences

- A delete-only page is a normal ingest request. A reconciliation that finds missed deletions (for sources whose binding has the deletion-lookup capability) sends them the same way.
- The ledger grows by one row per effective delete. `kb_api` still cannot read the reason; `effective_at` of a delete row is `observed_at` and is no longer only a record, it orders writes.
- A batch with a delete holds the repository's exclusive lock for its duration, like a revocation: ingest of that repository waits behind it and it waits for the writers in flight. Deletes are rarer than writes; this was not measured.
- A connector with a clock that is far ahead of its real time can make `observed_at` cover writes it has not read yet (up to 60 seconds ahead is accepted, more is refused), and a clock far behind makes the delete miss revisions it should cover. The rule trusts the connector's clock as much as `retrieved_at` already is.
- A restore brings back the deleted content together with the ledger rows made since dropped, as for revocations; the ledger is handled separately (#3, restore quarantine). A `delete` row is not replayed through `POST /v1/revoke`, which has no delete target: replay it with a connector client of the binding, as an ingest request of `deletes` with the row's original `effective_at` as `observed_at` ([operations](../operations.md#rollback)); `kb-restore` (#149) will handle delete rows.

## 繁體中文

**狀態：** 已採用（owner 在 #6 於 2027-01-02 的決定：刪除是墓碑操作，恢復授權要重新匯入） · **日期：** 2027-01-02 · **實作：** migration 0012、`db/delete.rs`、匯入的 `deletes`（#6 的第五個切片）

### 背景

來源裡的物件會消失：issue 被刪掉、頁面被移除。知識庫要停止提供它和從它衍生的內容，而且遲到或重播的舊寫入不能把它帶回來；來源把物件重新建立時，又要能再讀到。撤權不適合這件事：撤權永遠不會被撤回，而且物件的撤權涵蓋之後的每一個版本。

### 決策

1. **刪除是匯入的一種操作。** 匯入請求可以在 `items` 旁邊帶 `deletes: [{binding, source, object, observed_at}]`。`object` 是 `{type, native_id, fragment?}`，沒有 revision：它指的是整個項目，不是某一個版本。刪除先執行，項目後寫，在同一個交易裡，受同一個 checkpoint 柵欄管。一個批次可以只有刪除（`items: []`）。項目和刪除合計 1 到 100 個。
2. **走和撤權相同的路，記錄成 `deleted`。** 每個生效的刪除在撤權紀錄裡新增一列（target 是 `delete`、reason 是 `deleted`、沒有 revision；migration 0012），並取得下一個政策 epoch，所以正在執行的查詢會丟掉它的答案。接著用撤權的衍生關係走訪（`revoke::REVOKE_SQL`），把符合的證據和所有從它建出來的內容記進 `revoked_evidence`，各排一個 `purge` 工作。讀取本來就會排除 `revoked_evidence`，所以提交時刪除就生效；worker 的 `purge_evidence` 會刪掉內文、搜尋索引、關係邊、候選邊和宣告集合。撤權走的這條路沒有任何改動，紀錄仍然只能新增。
3. **順序規則。** 刪除涵蓋的是 connector 在 `observed_at` 當下或之前讀到的版本，**之後**讀到的不涵蓋。`observed_at` 是 connector 看到物件不見的時間，`retrieved_at` 是它讀到某個版本的時間；兩者都是 connector 自己的時間戳，到秒。這條規則從兩個方向套用：
   - 刪除送達時，套用在已經存下的證據（`retrieved_at <= observed_at`，以及從它建出來的內容）；
   - 寫入送達時，套用在紀錄裡已有的刪除（`revoke_if_covered`：物件的刪除時間等於或晚於項目的 `retrieved_at`，就涵蓋它，像撤權一樣當場寫成已刪除）。
   它比的是 connector 的時間，不是送達順序，所以刪除、遲到的舊寫入和重建，不管什麼順序都得到同樣的狀態；重播與打亂順序的測試會驗證。剛好在 `observed_at` 這一秒讀到的，算在刪除之前（往安全的一邊倒）。`observed_at` 最多可以比資料庫時鐘快 60 秒，`retrieved_at` 和 `acl_checked_at` 也一樣（超過就回 `400`）。如果 `retrieved_at` 沒有這個上限，時鐘偏快的 connector 寫入的版本，時間會晚於之後的任何刪除，刪除就涵蓋不到它。
4. **重建就是新版本。** 在 `observed_at` 之後讀到的版本，是新的證據、新的證據 ID，紀錄裡沒有任何一列涵蓋它，所以讀得到。`revoked_evidence` 裡的東西從來不會被拿掉，撤權也仍然不會被撤回：物件先前被撤權，之後的版本還是已撤銷，不管有沒有刪除。刪除不會解除先前的撤權。
5. **已存的識別值不會被改寫。** 刪除之後，同一個物件、同一個 revision 再送一次，結果是 `unchanged`，仍然是已刪除，就算 `retrieved_at` 比較晚也一樣：證據列不可變。重建必須用服務沒存過的 revision。revision 可能重複的 connector（重新計數的序號、固定值），要在 revision 裡加上會變的東西，例如重建的時間。和刪除在同一秒讀到的版本也是一樣：它算在刪除之前（往安全的一邊倒），會被存成已刪除，在新的 revision 出現之前一直讀不到。
6. **依時間冪等。** 某個時間點的刪除，如果同一個物件較早的刪除（針對某個 fragment 時，也包括整個物件的刪除）已經涵蓋到，結果是 `unchanged`，不會為這次重複新增紀錄列，但仍會走訪那一列涵蓋的範圍：物件在那一列的時間當下或之前讀到、卻還沒被標記的證據（比 0012 舊的 `kb-api` 會把這種寫入以有效狀態存下來）會被標記並清除，這次重複會透過一列同物件、同時間的紀錄列取得 epoch，回應是 `deleted`。只有完全沒有新涵蓋的內容時才是 `unchanged`、什麼都不寫，所以單純重播不會讓紀錄變長，也不會動 epoch。更晚時間的刪除則是新的一列。
7. **排他鎖。** 帶刪除的批次和撤權一樣，取 repo 的排他 advisory lock；沒帶刪除的批次維持共用鎖。刪除走訪的是已經存在的證據，如果有進行中的寫入它看不到，那筆證據就會在涵蓋它的刪除旁邊以有效狀態存下來。有一個測試讓六個舊版本和一個刪除同時進來，拿掉鎖就會失敗。
8. **刪除的範圍。** 只限 connector 自己的 binding 和來源（檢查方式跟項目一樣，不符就回 `403`）。衍生的證據不管它自己的 `retrieved_at`，一律透過衍生關係跟著處理。沒有 fragment 的刪除涵蓋物件和它所有的 fragment；有 fragment 的只涵蓋那個 fragment。
9. **回應就是證明。** 帶 `deletes` 的請求，回應會帶 `deletes: [{status}]`，每個刪除一個、依序，值是 `deleted` 或 `unchanged`。比這個欄位舊的伺服器會忽略請求欄位、回應也不帶它，所以送了刪除的 connector，看到回應沒有它就必須停下來，和 `checkpoint` 一樣。這種舊伺服器（認得 `checkpoint`、不認得 `deletes`）已經把項目寫進去、把游標推進到這一頁的結尾，而且丟掉了刪除。所以伺服器升級之後，connector 必須先用 `POST /v1/checkpoint` 讀到的新 `after`，把同樣的刪除再送一次，才能繼續往下：重送是安全的，因為刪除依時間冪等。維運人員要先啟動新的 `kb-api`，connector 才能送刪除（[維運](../operations.md#migration-只能往前)）。

### 替代方案

- **用 checkpoint 的 `seq` 排序。** 游標排的是 connector 送出的批次，不是來源事件的先後，而且沒帶 checkpoint 的請求根本沒有它。遲到重播的舊頁面，`seq` 比它所接續的刪除還新，分不出新舊。
- **用送達順序（最後寫入的贏）。** 遲到的舊寫入會把物件帶回來，正是 issue 明確排除的情況，狀態也會跟著請求順序改變。
- **用 revision 排序。** 非程式碼物件的 revision 是 provider 自己的不透明文字，服務沒辦法比較。
- **另開一張 `tombstones` 表。** 撤權紀錄已經有 epoch、只能新增的保證、binding 和 repo 的鍵，以及每個寫入端的讀取方式。另開一張表要全部再做一遍，而且每個判斷「是否已撤銷」的地方都要多查一次。
- **同一個 revision 重建時讓證據列重新生效。** 證據列不會被改寫（讀取端或快照可能已經看過它的 digest），而且清除是最終的。

### 影響

- 只有刪除的頁面就是一般的匯入請求。對帳時找到漏掉的刪除（針對 binding 有刪除查詢能力的來源），用同樣的方式送。
- 紀錄每個生效的刪除多一列。`kb_api` 仍然讀不到 reason；刪除那一列的 `effective_at` 就是 `observed_at`，它不再只是紀錄，還決定寫入的順序。
- 帶刪除的批次整個期間都握著 repo 的排他鎖，和撤權一樣：那個 repo 的匯入要排在它後面，它自己要等進行中的寫入。刪除比寫入少見；這一點沒有量測。
- connector 的時鐘如果比真實時間快很多，`observed_at` 會涵蓋它還沒讀到的寫入（最多快 60 秒會被接受，超過就拒絕）；慢很多則會讓刪除漏掉該涵蓋的版本。這條規則對 connector 時鐘的信任程度，和 `retrieved_at` 本來就有的一樣。
- 還原會把已刪除的內容連同還原點之後被丟掉的紀錄列一起帶回來，和撤權的情況一樣；紀錄另外處理（#3，還原隔離）。`delete` 那一列不能用 `POST /v1/revoke` 重播，因為它沒有 delete 這個 target：要用該 binding 的 connector 用戶端，送只有 `deletes` 的匯入請求，`observed_at` 用那一列原本的 `effective_at`（[維運](../operations.md#繁體中文)）；`kb-restore`（#149）之後會處理 delete 那些列。
