# ADR 0005: The exact end of a generation, and the cursors it was made with

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #6](https://github.com/libterty/knowledge-platform/issues/6) · [ADR 0004](0004-sync-cursors.md)

## English

**Status:** Accepted (owner decision of 2027-01-02 on #6: the service records each binding's cursor in `snapshot.sources` and fixes the cutoff limit) · **Date:** 2027-01-02 · **Implemented in:** migration 0010, `db/snapshots.rs`, the `sources` of the rebuild response (third slice of #6)

### Context

A generation was built from the evidence and claim sets with `recorded_at <= cutoff_at`. Both times are the start of the writing transaction cut to the second, so a batch that committed after the rebuild was asked for could be in the generation (same second, or an ingest that started first and committed later), and a batch that was in it could not be tied to a cursor. The owner asked for the limit to be fixed and for each binding's cursor to be recorded with the generation, so that "the generation holds the batches up to these cursors" is true and can be checked.

### Decision

1. **The cutoff is a position in the order of writes.** `evidence` and `claim_sets` get `ingest_seq`, the next value of the sequence `ingest_seq`, taken by the insert itself (the column default; `kb_api` may use the sequence but cannot choose a number). A snapshot gets `cutoff_seq` the same way. A generation holds the rows with `ingest_seq <= cutoff_seq`. A pinned query keeps its time limit (`as_of` capped at `cutoff_at`) and also reads nothing above `cutoff_seq`, in every statement that reads evidence (`window_where` in `db/query.rs`, shared by the direct read, the neighbor read, the recheck and the relation lookups).
2. **The rebuild takes the repository's exclusive advisory lock, for its own short transaction.** It is the lock a revocation takes, and every writer already takes the shared one before its first insert (`kb.revocation:<repository>`). The exclusive request waits for the batches in flight, and PostgreSQL queues later shared requests behind it, so no batch starts while it waits. With the lock held, `create_building` inserts the snapshot (which takes `cutoff_seq`), copies the repository's cursors to `snapshot_sources`, and queues the build. Each is a statement of its own after the lock, so in READ COMMITTED it sees everything the lock waited for. Every row of the repository with a number at or below the cutoff is committed, every row written later has a higher number, and a cursor commits in the same transaction as its batch, so the cursors and the rows agree exactly.
3. **`snapshot_sources(repository_id, generation, binding_id, seq, position)`** holds one row per binding that had a cursor. A binding with no cursor has no row, which is `seq` 0, the convention of `sync_cursors`; it is not listed, and a binding created later is in the same position. Append-only for every role (owner included, as `sync_cursors` is against DELETE). `kb_api` writes it, copying `sync_cursors`, and is trusted with that as it is with ingest.
4. **Only the operator gets the list.** The rebuild response carries `sources: [{binding, checkpoint, seq}]` (`checkpoint` is the position; `seq` is an optional field added to `snapshot/v1` as a minor change). It names bindings and shows positions the connector wrote, so it is not in a query response: a reader gets `snapshot: {generation}` and no list, and a gap never names a source the reader may not see ([ADR 0003](0003-permission-and-revocation.md)). How sync gaps are shown to readers is still open on #6; when it is decided it must filter by the reader's purposes, as the evidence itself is.
5. **Existing rows keep what they had.** The migration gives each distinct `recorded_at` second, across both tables, the next number in time order, and each existing snapshot the number of the last second at or before its `cutoff_at`. `ingest_seq <= cutoff_seq` then holds for exactly the rows that `recorded_at <= cutoff_at` held for. Existing generations have no `snapshot_sources`. The default of `snapshots.cutoff_at` becomes the clock at the insert (`clock_timestamp()`, cut to the second), which is after the commit of every row the generation holds, so the time limit of a pinned query never cuts off a row the generation holds.
6. **`recorded_at` stays.** It is the start of the ingest transaction cut to the second, for display and for the bitemporal `as_of` of a query. It no longer decides what a generation holds.

### Alternatives

- **Microsecond `recorded_at` from `clock_timestamp()`, with the same lock.** It would also work while the clock never goes backwards. A sequence does not depend on the clock (a step of NTP, a restored virtual machine) and shows order directly, for the price of one column and one index.
- **Read `last_value` of the sequence.** It needs `SELECT` on the sequence for `kb_api` and gives a value that may already have been handed out; taking the next value in the insert of the snapshot needs nothing more than `USAGE`.
- **A number per batch instead of per row.** It would need the number to be passed to every insert (`candidates`, `evidence`); the column default gives the same guarantee, because every row is inserted while the shared lock is held.
- **Forbid `kb_api` from writing `snapshot_sources` and use a function.** A `SECURITY DEFINER` function would tie the rows to `sync_cursors` in the database. It was left out because `kb_api` is already trusted with the evidence it writes, and the function is a second place to keep in step with the schema. Revisit it when the roles are split (see the known limit in [operations](../operations.md#known-limits)).

### Consequences

- A rebuild waits for the slowest batch in flight, and ingest for that repository waits behind it until the rebuild commits. Measured in a debug build, 4 writers of 50-item batches without pause: a rebuild took 720 ms at the median and 1.0 s at most (4 ms with no writer), and a batch took 620 ms at the median while rebuilds came every 250 ms (270 ms before). A rebuild and a revocation of one repository wait for each other. Production numbers are unmeasured.
- The cursors of a generation say that the batches up to them are in it, not that a connector has finished; the operator compares them with what the connector reports before relying on the generation.
- Numbers are an order, not a count: rolled-back writes leave gaps and other repositories use numbers too. A restore brings the sequence back to its value at the backup; no generation that survives holds a reused number.
- The exactness holds only if every insert into `evidence` and `claim_sets` happens while the repository's shared lock is held. The database does not enforce it; the two insert points carry a comment. A writer that skips the lock can commit a row below a generation's cutoff after the generation was made.
- The transaction must be READ COMMITTED (the handler sets it as its first statement, and `create_building` refuses anything else), so a database default of REPEATABLE READ does not make the copied cursors lag. The wait for the lock is bounded by `lock_timeout` of 5 seconds: the request writes nothing and answers `503` with `Retry-After: 1`.
- Rolling back to a binary older than 0010 needs `kb-api` and `kb-worker` together, and no rebuild while they are mixed ([operations](../operations.md#migrations-are-forward-only)).
- The sync-gap wording for readers and restore of cursors stay open on #6; tombstones are [ADR 0006](0006-delete-tombstones.md).

## 繁體中文

**狀態：** 已採用（owner 在 #6 於 2027-01-02 的決定：由服務把每個 binding 的游標記在 `snapshot.sources`，並修掉截止時間的限制） · **日期：** 2027-01-02 · **實作：** migration 0010、`db/snapshots.rs`、重建回應的 `sources`（#6 的第三個切片）

### 背景

世代原本用 `recorded_at <= cutoff_at` 取證據和宣告集合。這兩個時間都是寫入交易開始的時間，而且只取到秒，所以在要求重建之後才提交的批次，可能被包進世代（同一秒，或先開始、後提交的匯入），而已經在世代裡的批次也無法對應到任何游標。owner 要求修掉這個限制，並且把每個 binding 的游標跟世代一起記下來，這樣「世代包含這些游標以前的批次」才是真的，也查得出來。

### 決策

1. **截止點是寫入順序上的一個位置。** `evidence` 和 `claim_sets` 各有 `ingest_seq`，值是 sequence `ingest_seq` 的下一個值，由 insert 本身取（欄位預設值；`kb_api` 可以用這個 sequence，但不能自己挑編號）。快照用同樣的方式取 `cutoff_seq`。世代包含 `ingest_seq <= cutoff_seq` 的資料列。指定世代的查詢保留原本的時間限制（`as_of` 不超過 `cutoff_at`），另外在每一個讀取證據的語句裡都不讀 `cutoff_seq` 以上的資料（`db/query.rs` 的 `window_where`，直接讀取、相鄰證據、重新檢查和關係查詢共用）。
2. **重建在自己很短的交易裡取得 repo 的排他 advisory lock。** 這把鎖就是撤權用的那一把，而每個寫入者在第一次 insert 之前本來就取得共用的那一把（`kb.revocation:<repository>`）。排他鎖的請求會等進行中的批次，PostgreSQL 會把之後的共用鎖請求排在它後面，所以等待期間不會有新的批次開始。鎖取得之後，`create_building` 新增快照（取得 `cutoff_seq`）、把該 repo 的游標複製到 `snapshot_sources`、排入建置工作。每一步都是鎖之後獨立的語句，所以在 READ COMMITTED 下看得到鎖所等待的所有內容。該 repo 編號不超過截止點的每一列都已提交，之後寫入的列編號一定更大，而游標和它的批次在同一個交易提交，所以游標和資料列完全一致。
3. **`snapshot_sources(repository_id, generation, binding_id, seq, position)`** 每個有游標的 binding 一列。沒有游標的 binding 沒有資料列，也就是 `seq` 0，沿用 `sync_cursors` 的慣例，不列出；之後才建立的 binding 也是同樣的狀況。任何角色都不能改動（DELETE 連 owner 也擋，和 `sync_cursors` 一樣）。`kb_api` 從 `sync_cursors` 複製寫入，對它的信任和對匯入的信任一樣。
4. **只有維運人員拿得到這份清單。** 重建回應帶 `sources: [{binding, checkpoint, seq}]`（`checkpoint` 是位置；`seq` 是 `snapshot/v1` 以小版本變更新增的選填欄位）。它點名 binding，也顯示 connector 寫的位置，所以不放進查詢回應：讀取端只拿到 `snapshot: {generation}`，沒有清單，缺口也不會點名讀取端看不到的來源（[ADR 0003](0003-permission-and-revocation.md#繁體中文)）。同步缺口要怎麼呈現給讀取端，仍在 #6 上待決定；決定後必須依讀取端的用途過濾，和證據本身一樣。
5. **既有資料列維持原樣。** migration 依時間順序，替兩張表裡每一個不同的 `recorded_at` 秒數編下一個號碼，每個現有快照則取不晚於它 `cutoff_at` 的最後一秒的號碼。這樣 `ingest_seq <= cutoff_seq` 涵蓋的，正好就是原本 `recorded_at <= cutoff_at` 涵蓋的資料列。既有的世代沒有 `snapshot_sources`。`snapshots.cutoff_at` 的預設值改成 insert 當下的時鐘（`clock_timestamp()`，取到秒），它晚於世代包含的每一列的提交，所以指定世代的查詢的時間限制，不會把世代包含的資料列切掉。
6. **`recorded_at` 保留。** 它仍是匯入交易開始的時間（取到秒），用來顯示，以及查詢的雙時間軸 `as_of`，不再決定世代包含什麼。

### 替代方案

- **用 `clock_timestamp()` 記微秒的 `recorded_at`，搭配同一把鎖。** 只要時鐘不倒退，也行得通。sequence 不依賴時鐘（NTP 校正、還原的虛擬機），而且直接表達先後順序，代價是多一個欄位和一個索引。
- **讀 sequence 的 `last_value`。** `kb_api` 需要 sequence 的 `SELECT` 權限，而且讀到的值可能已經發出去了；在新增快照的 insert 裡取下一個值，只需要 `USAGE`。
- **每個批次一個編號，而不是每一列一個。** 編號得傳進每個 insert（`candidates`、`evidence`）；欄位預設值給的保證一樣，因為每一列都是在持有共用鎖時新增的。
- **不讓 `kb_api` 寫 `snapshot_sources`，改用函式。** `SECURITY DEFINER` 函式可以在資料庫內把資料列綁到 `sync_cursors`。沒採用，是因為 `kb_api` 本來就被信任寫入證據，而函式是另一個要和 schema 同步維護的地方。等角色拆開時再重新評估（見[維運](../operations.md#已知限制)的已知限制）。

### 影響

- 重建要等進行中最慢的批次，該 repo 的匯入則排在它後面，直到重建提交。量測條件是 debug 建置、4 個寫入者不間斷送每批 50 項：重建的中位數 720 ms、最長 1.0 秒（沒有寫入者時 4 ms）；每 250 ms 重建一次期間，一個批次的中位數是 620 ms（之前 270 ms）。同一個 repo 的重建和撤權會互相等待。正式環境的數字還沒量過。
- 世代的游標表示游標以前的批次都在裡面，不表示 connector 已經跑完；維運人員要先拿它和 connector 的回報比對，再採用這個世代。
- 編號是順序，不是計數：回滾的寫入會留空號，其他 repo 也會用掉編號。還原會讓 sequence 回到備份當時的值；還原後留下的世代不會包含任何重複使用的編號。
- 確切的截止點成立的前提是：每一次寫入 `evidence` 和 `claim_sets`，都在持有 repo 共用鎖時進行。資料庫不會強制這一點，兩個 insert 處有註解提醒。略過這把鎖的寫入者，可能在世代建立之後，才提交一筆編號低於該世代截止點的資料列。
- 交易必須是 READ COMMITTED（處理程式在第一個語句就設定，`create_building` 遇到其他層級會拒絕），所以資料庫預設是 REPEATABLE READ 也不會讓複製的游標落後。等待鎖有上限，`lock_timeout` 是 5 秒：逾時就什麼都不寫，回 `503` 和 `Retry-After: 1`。
- 要回退到比 0010 舊的執行檔，`kb-api` 和 `kb-worker` 必須一起回退，並且在兩個版本並存時不要要求重建（見[維運](../operations.md#migration-只能往前)）。
- 同步缺口對讀取端的說法，以及還原時游標怎麼處理，仍在 #6 上待決定；刪除標記見 [ADR 0006](0006-delete-tombstones.md)。
