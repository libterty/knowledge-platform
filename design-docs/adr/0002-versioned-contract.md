# ADR 0002: A versioned wire contract, v1, with versioned claim sets

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2)

## English

**Status:** Accepted · **Date:** 2026-12-28 · **Implemented in:** #47 (contract), #49 (HTTP API), #51 (relation claims)

### Context

The service and its clients are released on their own schedules ([ADR 0001](0001-standalone-kb-service.md)). repo-context-review copies the schemas and reads them with its own types, offline. An old client will meet a newer service, and the reverse. The contract must say which changes are safe, and an unknown version or value must never be read as a known one.

### Decision

1. **The JSON Schemas in `contracts/v1/` are the source of truth.** `crates/kb-contract` mirrors them in Rust, and tests check that the examples and the main rules agree between the two. The known differences are listed and pinned by tests ([contracts/README.md](../../contracts/README.md#known-differences-between-the-schemas-and-the-rust-types)).
2. **Every document carries `"schema": "<kind>/v<major>"`.** A missing tag is an error, never read as v1.
   - A minor change adds an optional field, adds a value to an open set or loosens a limit. The tag stays the same. Readers ignore unknown fields: no schema sets `additionalProperties: false`, and the Rust types do not deny unknown fields.
   - A major change removes, renames or retypes a field, makes an optional field required, narrows a value or changes a meaning. It gets a new tag and a new directory (`v2/`).
   - The service answers an unsupported major with `400 unsupported_schema_version` and every other decoding failure with `400 invalid_request`, in a fixed message that never repeats the input.
3. **Open sets fail closed.** An unknown `sensitivity` is treated as `restricted`, and an unknown claim `state` does not apply. All other enums are closed.
4. **Evidence identity includes the source.** The evidence ID hashes a length-prefixed preimage of the scope, `source.provider`, `source.instance`, the binding and the object (type, native ID, revision, fragment). The same issue number from two bindings or two source instances is two pieces of evidence.
5. **Evidence has no pull request fields.** A review query and an onboarding query read the same evidence; only the query differs.
6. **Code versions are commit SHAs; external facts are bitemporal.** `commit`, `file` and `symbol` revisions are 40 or 64 hex characters. Other evidence carries `event_time` as well as the server's `recorded_at`, and a query with `as_of` sees only what was recorded by then.
7. **Relation claims are versioned claim sets (additive v1, #51).** An ingest item may carry up to 1000 `relations`. They are stored as candidates (`relation_candidates`), not as relations. The claims of one item form a claim set of its evidence (`claim_sets`), numbered 1, 2, 3 in arrival order; the newest set wins and older sets stay as history. A resend of an unchanged item with different claims appends a set and is answered `unchanged`. An empty list is a set too, so it retracts the claims before it. Nothing is updated: a new version is new rows. A `to` that names another repository's node is stored as text and never looked up.

Owner decisions on claim sets (2026-12-28): omitted relations retract (keep), no cap on set history yet (the snapshot build reads only the newest set), and an appended set is still answered `unchanged`.

The **Claim** record of the data model (a statement with a state such as Proposed or Verified) is a different thing from a relation claim set. It is defined in the contract and has no table yet.

### Consequences

- An old client keeps working after a minor change, and an unsupported major fails with a clear code instead of being guessed.
- Every additive change still needs a schema update, a Rust update, an example and a parity test in the same PR.
- JSON Schema cannot compare two fields, so `valid_to >= valid_from`, `line_end >= line_start` and the code-object `location.revision` rule are checked in Rust only. A reader that validates only with the schema must add these checks.
- Claim set history grows with every changed resend. There is no cap yet.
- `relations` on ingest (#51) was added to v1 as an optional field. It did not need a v2.

## 繁體中文

**狀態：** 已採用 · **日期：** 2026-12-28 · **實作：** #47（契約）、#49（HTTP API）、#51（關係宣告）

### 背景

服務和使用端各自發布（[ADR 0001](0001-standalone-kb-service.md#繁體中文)）。repo-context-review 把 schema 複製過去，用自己的型別離線讀取。舊版使用端一定會碰到新版服務，反過來也一樣。契約要講清楚哪些變更是安全的，而且看不懂的版本或值絕對不能當成看得懂的來處理。

### 決策

1. **以 `contracts/v1/` 的 JSON Schema 為準。** `crates/kb-contract` 用 Rust 對應同一份定義，測試會確認範例和主要規則兩邊一致。刻意保留的差異都列出來，並有測試固定住（[contracts/README.md](../../contracts/README.md#known-differences-between-the-schemas-and-the-rust-types)）。
2. **每份文件都帶 `"schema": "<kind>/v<major>"`。** 沒有這個標記就是錯誤，不會當作 v1。
   - 小版本變更：新增選填欄位、在開放集合加一個值、放寬上限。標記不變。讀取端略過不認得的欄位：schema 都沒設 `additionalProperties: false`，Rust 型別也不拒絕未知欄位。
   - 大版本變更：刪除、改名或改型別、選填改必填、縮小允許的值、改變欄位意義。要換新標記和新目錄（`v2/`）。
   - 服務遇到不支援的大版本回 `400 unsupported_schema_version`，其他解碼失敗一律回 `400 invalid_request`。錯誤訊息是固定文字，不會重複請求內容。
3. **開放集合遇到未知值一律從嚴。** 不認得的 `sensitivity` 當成 `restricted`，不認得的 claim `state` 不套用。其他列舉都是封閉的。
4. **證據的識別包含來源。** 證據 ID 是把範圍、`source.provider`、`source.instance`、binding 和物件（類型、原生 ID、版本、片段）加上長度前綴後算出的雜湊。兩個 binding 或兩個來源執行個體裡同號的 Issue，是兩筆不同的證據。
5. **證據沒有 PR 欄位。** 審查查詢和新人導覽查詢讀的是同一筆證據，差別只在查詢本身。
6. **程式碼版本用 commit SHA，外部事實記兩種時間。** `commit`、`file`、`symbol` 的版本是 40 或 64 個十六進位字元。其他證據除了伺服器寫入的 `recorded_at`，還有 `event_time`。帶 `as_of` 的查詢只看得到那個時間點以前寫入的資料。
7. **關係宣告以有版本的宣告集合保存（v1 新增欄位，#51）。** 匯入的每個項目最多可以帶 1000 條 `relations`。它們存成候選邊（`relation_candidates`），還不是正式的關係。同一個項目的宣告組成那筆證據的一個宣告集合（`claim_sets`），依抵達順序編號 1、2、3，最新的集合為準，舊的留作歷史。內容沒變的項目帶著不同的宣告重送，會新增一個集合，回應仍是 `unchanged`。空清單也算一個集合，等於撤回前一版的宣告。既有資料不會改寫，新版本就是新的資料列。`to` 指向別的 repo 的節點時，只存成文字，不會去查。

宣告集合的 owner 決策（2026-12-28）：沒帶的關係視為撤回（維持現狀）；集合歷史暫不設上限（快照建置只讀最新集合）；新增集合時回應仍是 `unchanged`。

資料模型裡的 **Claim** 紀錄（帶 Proposed、Verified 等狀態的陳述）和關係宣告集合是兩回事。契約已經定義，但還沒有資料表。

### 影響

- 小版本變更後舊使用端照常可用；不支援的大版本會拿到明確的錯誤碼，服務不會把它猜成別的版本。
- 即使只是新增欄位，同一個 PR 也要一起改 schema、Rust 型別、範例和一致性測試。
- JSON Schema 無法比較兩個欄位，所以 `valid_to >= valid_from`、`line_end >= line_start` 和程式碼物件的 `location.revision` 規則只在 Rust 檢查。只用 schema 驗證的讀取端要自己補上這幾項。
- 每次帶著不同宣告重送，集合歷史就多一筆，目前沒有上限。
- 匯入的 `relations`（#51）以選填欄位加進 v1，不需要開 v2。
