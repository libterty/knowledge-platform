# Data flow and privileges

[English](#english) · [繁體中文](#繁體中文) · [Design index](README.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2) · [Issue #3](https://github.com/libterty/knowledge-platform/issues/3) · [Issue #9](https://github.com/libterty/knowledge-platform/issues/9)

As implemented through migrations 0001–0010 (first PRs #47–#51 and #54; the sync cursor of migration 0009 and the exact cutoff of migration 0010 are #6).

```mermaid
flowchart LR
    CON[Connector client] -- "POST /v1/ingest" --> API
    RDR[Reader client] -- "POST /v1/query" --> API
    POL[Policy client] -- "POST /v1/revoke" --> API
    OPR[Operator client] -- "POST /v1/rebuild" --> API
    CON -- "POST /v1/checkpoint" --> API
    OWN[Owner] -- "kb-migrate, SQL as kb_owner" --> CFG
    OWN -- "fence, purge (SQL)" --> SNP

    API["kb-api (role kb_api)"]
    WRK["kb-worker (role kb_worker)"]

    subgraph DB["PostgreSQL"]
        CFG["repositories, source_bindings, api_clients"]
        CUR["sync_cursors"]
        EV["evidence"]
        ACL["acl_checks, acl_state"]
        LIN["evidence_basis"]
        CAN["claim_sets, relation_candidates"]
        REV["revocations, revoked_evidence"]
        OUT["outbox"]
        DER["evidence_search, relations"]
        SNP["snapshots"]
        SRC["snapshot_sources"]
    end

    API -- read --> CFG
    API -- "read; advance with a batch" --> CUR
    API -- "append, read" --> EV
    API -- "append checks, read state" --> ACL
    API -- "append, read" --> LIN
    API -- "append, read" --> CAN
    API -- "append, read" --> REV
    API -- "enqueue index, purge, build_snapshot" --> OUT
    API -- "read search and relations" --> DER
    API -- "insert building, read" --> SNP
    API -- "copy the cursors at a rebuild, read" --> SRC

    WRK -- "read repositories only" --> CFG
    WRK -- "read; purge sets body NULL" --> EV
    WRK -- "read newest sets; purge deletes" --> CAN
    WRK -- "read revoked_evidence" --> REV
    WRK -- "claim, update state" --> OUT
    WRK -- "write index and relations; purge deletes" --> DER
    WRK -- "read, publish ready" --> SNP
```

## English

### Who calls what

Every client is a row in `api_clients`, found by the SHA-256 of its bearer token. Its tenant and binding or repository come from that row, never from the request. All four client kinds reach the database as `kb_api`: the database role separates the API from the worker and the owner, and the service code separates the client kinds.

| Principal | Bound to | Endpoint | Reads (through `kb_api`) | Writes (through `kb_api`) |
|---|---|---|---|---|
| Connector | one binding | `POST /v1/ingest`, `POST /v1/checkpoint` | `source_bindings`, `repositories` (policy epoch), `evidence`, `revocations`, `revoked_evidence`, `evidence_basis`, `claim_sets`, `relation_candidates`, `sync_cursors` (its own binding's row) | appends `evidence`, `acl_checks`, `evidence_basis`, `claim_sets`, `relation_candidates`, `outbox` (`index`); `revoked_evidence` and `outbox` (`purge`) when the new evidence is already covered by a revocation; inserts or advances its binding's `sync_cursors` row by one, as the last statement of a batch whose request carries a `checkpoint` with `advance_to` |
| Reader | one repository, its purposes and audiences | `POST /v1/query` | `repositories`, `source_bindings`, `evidence`, `acl_state`, `evidence_search`, `revoked_evidence`, `snapshots`, `relations` | nothing |
| Policy | one repository | `POST /v1/revoke` | `repositories`, `source_bindings`, `evidence`, `evidence_basis`, `revoked_evidence`, `revocations` (`revocation_id`, `policy_epoch` of its own insert) | appends `revocations` (the trigger raises `repositories.policy_epoch`), `revoked_evidence`, `outbox` (`purge`) |
| Operator | one repository | `POST /v1/rebuild` | `repositories`, `sync_cursors`, `source_bindings` | a `building` row in `snapshots` (the trigger takes the next `repositories.last_generation`; the database takes `cutoff_seq`), the repository's cursors copied to `snapshot_sources`, and an `outbox` job `build_snapshot` for it, in one transaction that holds the repository's exclusive lock |
| Org operator | — | none | No endpoint exists. Inventory and health are not built. | — |
| `kb-worker` | — | outbox | `outbox`, `repositories`, `evidence`, `revoked_evidence`, `snapshots`, `claim_sets`, `relation_candidates` | `evidence_search`; `relations` of the generation it builds; `snapshots` state `ready`; `outbox` state; `purge_evidence()` deletes derived rows of revoked evidence |
| Owner | — | `kb-migrate`, SQL | everything | schema; `repositories`, `source_bindings`, `api_clients` (there is no endpoint for them); fences and purges `snapshots` ([operations](operations.md#snapshots)) |

Derived evidence (an item with a `derivation`) is never less sensitive than anything it was built from. The sensitivity in effect, the one `acl_state` holds and every read and the sharing rule use, is the strictest of the levels recorded for the item itself and the level in effect of each item in its basis, at any depth of the lineage (`unknown` ranks with `restricted`, as for any other level). The database keeps this on write: a new basis edge makes the derived item take its basis's level, and every later tightening of an item is pushed to everything built from it, in the same transaction. A looser check never loosens anything, and a derived item never tightens its own basis. So a summary of `restricted` evidence that its connector calls `internal` gets no excerpt, and evidence whose basis is tightened later loses its excerpt at once. Revoking a basis still revokes everything built from it. Only the sensitivity is inherited; permission age, `valid_to` and `expires_at` are not.

The sync cursor. Each binding has at most one row in `sync_cursors`: `seq`, how many times it has advanced, and `position`, text of 1 to 1,024 bytes that the connector chose and the service never interprets. An ingest request may carry `checkpoint: {after, advance_to?}`. The service takes a per-binding advisory lock and then locks the binding's cursor row, after the repository's shared lock and before the first item (every request with a checkpoint, a fence check too, waits at that lock), and answers `409 conflict` without `item` and writes nothing when `after` is not the row's `seq` (no row counts as 0). With `advance_to` it writes the items and then moves the cursor to `after + 1` and that position, the last statement before the commit, so a failed cursor write rolls the items back and a failed item leaves the cursor as it was. A revoked binding is answered `403` before the cursor is looked at, by `POST /v1/checkpoint` as well. The answer carries `checkpoint: {seq, position?}` exactly when the request did, and `POST /v1/checkpoint` returns the caller's own cursor, `seq` 0 with no position before the first advance. A cursor records ingestion progress and says nothing about permissions ([ADR 0004](adr/0004-sync-cursors.md)).

Only the reader endpoint returns content. A reader gets an excerpt only after the second permission check and the sharing rules ([ADR 0003](adr/0003-permission-and-revocation.md)). The connector and policy endpoints return IDs, statuses and the policy epoch; the rebuild endpoint returns the new generation, the state `building` and the cursors it recorded (`sources`; they name bindings, so only an operator gets them).

A rebuild names a repository, a code revision (required) and optionally a binding. The binding is stored in `snapshots.requested_binding` and does not narrow the build: the worker builds the whole repository. The reason in the request is neither stored nor logged.

The end of a generation is a number, not a time. The rebuild transaction takes the repository's exclusive advisory lock (the one a revocation takes). It waits for every batch in flight and holds the batches that come after it back until the rebuild commits. Then the insert of the snapshot takes the next value of the sequence `ingest_seq` as `cutoff_seq`, and the cursors of all the repository's bindings are copied to `snapshot_sources`. Every writer takes the repository's shared lock before its first insert, and each row of `evidence` and `claim_sets` takes its own `ingest_seq` from the same sequence when it is inserted. So every row of the repository with a number at or below `cutoff_seq` is committed, every row written later has a higher number, and each cursor is the one of the last batch whose rows are below the cutoff: a cursor and its items commit together, so they are either both in the generation or both out. A pinned query reads no evidence above the `cutoff_seq` of its generation, besides the time limit it always had ([ADR 0005](adr/0005-exact-snapshot-cutoff.md)). `recorded_at` stays the start of the ingest transaction cut to the second, for display and for `as_of`. A binding with no cursor has no row in `snapshot_sources`, as it has none in `sync_cursors`: no row reads as `seq` 0. Generations made before migration 0010 have no rows there.

The worker builds the relations of a generation from the claims stored up to its cutoff: for each piece of evidence whose `ingest_seq` is at or below the generation's `cutoff_seq` and which is not revoked, the newest claim set whose `ingest_seq` is at or below it. An edge with a location counts only where its revision is the snapshot's `git_sha`; an edge without one always counts. Variants of one edge become one relation: the highest confidence, then the strongest resolution. At the end the worker takes the repository's shared lock, purges the evidence of this generation that was revoked while it built, and sets the snapshot `ready`. A ready generation gets no new relations, but a revocation's purge still deletes the relations of revoked evidence from every generation.

A reader with objects in its query also gets the evidence one hop away in the generation it reads, at most 50 items: for an edge that starts at a requested object, the evidence of the object it points to; for an edge that ends at one, the evidence that cites the edge. The edge counts only when the evidence that cites it passes the same read checks (tenant, time window, retention, permission age, revocation, purpose) as any evidence a reader gets, but not the fresh-clock recheck at that point; so does the evidence found through it. For an edge that starts at a requested object, that evidence must also pass the sharing rules for the request's recipients (a sensitivity that allows excerpts, at least one recipient, and for a model recipient a binding with `external_model` and the region listed), because the answer would otherwise tell the recipient a link that only that evidence states. The sharing rules are applied in the query that reads these edges, before the bound: only the first 1,000 edge-evidence rows (by evidence ID) that pass them are followed, and edge evidence that fails them is not counted. If there are more that pass, the rest are not followed and the answer has the gap `relations_truncated`, so the gap never depends on edges the recipients may not be told about. A query with no recipient never follows an outgoing edge, reads none of these settings and reports no gap. A neighbor whose edges all fail this is left out, with no gap. The evidence that carries each outgoing edge is checked again with the fresh clock, together with the returned rows and under the sharing settings it has then: a neighbor stays only if at least one of its edges' evidence still passes both, otherwise it is dropped, and the gap is `permission_unverified` when that is all the recheck dropped. Code evidence found through an edge must be at the revision the generation was built for.

### Database privileges

From the `GRANT` statements of migrations 0001–0010. `PUBLIC` has nothing on any table or function; the database-level revoke is deployment step 1 ([operations](operations.md#deploy)), not a migration. "cols" means a column grant: columns left out are set by the database (IDs, `recorded_at`, `policy_epoch` of a revocation, outbox `state`, a snapshot's generation, state, cutoff and times) and a caller cannot choose them.

| Table | `kb_api` | `kb_worker` | Guard beyond grants |
|---|---|---|---|
| `repositories` | SELECT | SELECT | `policy_epoch` changes only by one, only from the trigger on `revocations`; `last_generation` changes only by one, only from the trigger on `snapshots` |
| `source_bindings` | SELECT | — | `binding_key` and `repository_id` cannot change |
| `api_clients` | SELECT | — | stores token hashes only; `kind` is `connector`, `reader`, `policy` or `operator` |
| `evidence` | SELECT, INSERT (cols, not `recorded_at` or `ingest_seq`) | SELECT | `kb_api` can only insert; no application role can update or delete (no trigger, so the owner can); only `purge_evidence()` sets `body` to `NULL` |
| `acl_checks` | SELECT, INSERT (cols, not `recorded_at`) | — | `kb_api` can only insert; no application role can update or delete (no trigger, so the owner can) |
| `acl_state` | SELECT | — | written only by the trigger on `acl_checks` and the one on `evidence_basis` (see the sensitivity of derived evidence above) |
| `outbox` | INSERT (`repository_id`, `kind`, `evidence_id`, `generation`) | SELECT, UPDATE (`state`, `attempts`, `available_at`, `last_error_code`, `updated_at`) | a `build_snapshot` job names a generation and no evidence, every other kind the reverse; one build job per generation; `last_error_code` holds a short code, never source text |
| `evidence_search` | SELECT | SELECT, INSERT, UPDATE (`tsv`, `indexed_at`) | — |
| `relations` | SELECT | SELECT, INSERT | the identity is a generated SHA-256 of the edge's columns, unique per repository and generation; a location is all present or all absent; no application role can delete, `purge_evidence()` does |
| `snapshots` | SELECT, INSERT (`repository_id`, `git_sha`, `requested_binding`) | SELECT, UPDATE (`state`, `published_at`) | the generation comes from a trigger and `cutoff_seq` from the database (the next value of `ingest_seq`: `kb_api` may use the sequence, not choose a number); what a snapshot is built from, `cutoff_at` and `cutoff_seq` included, cannot change; only `building` → `ready` (a member of `kb_worker`, which also sets `published_at`), `building` or `ready` → `fenced` and `fenced` → `purged` (a member of `kb_owner` that is not a member of `kb_worker`); no DELETE or TRUNCATE, owner included |
| `snapshot_sources` | SELECT, INSERT | — | the cursors of a generation, copied from `sync_cursors` when the rebuild creates it; no UPDATE, DELETE or TRUNCATE, owner included; a row is a real cursor value (`seq` 1 or more, a position of 1 to 1,024 bytes), one per binding and generation |
| `revocations` | SELECT (all but `reason`), INSERT (cols, not `policy_epoch`, `recorded_at`) | — | no UPDATE, DELETE or TRUNCATE, owner included; a row is a binding revocation, an object revocation or a delete tombstone (`target`, [ADR 0006](adr/0006-delete-tombstones.md)) |
| `revoked_evidence` | SELECT, INSERT | SELECT | no UPDATE, DELETE or TRUNCATE, owner included |
| `evidence_basis` | SELECT, INSERT | — | no UPDATE, DELETE or TRUNCATE, owner included |
| `claim_sets` | SELECT, INSERT (cols, not `recorded_at` or `ingest_seq`) | SELECT | no UPDATE or TRUNCATE; DELETE only once the evidence is revoked |
| `relation_candidates` | SELECT, INSERT (cols, not `candidate_pk`) | SELECT | no UPDATE or TRUNCATE; DELETE only once the evidence is revoked |
| `sync_cursors` | SELECT, INSERT (`binding_id`, `repository_id`, `seq`, `position`), UPDATE (`seq`, `position`) | — | the first row has `seq` 1 and every update moves it by one, for every role; the ids never change; `updated_at` is the database clock's; `position` is 1 to 1,024 bytes; no DELETE or TRUNCATE for any role, and only DDL (disabling the trigger) gets past that |

| Function | Who may execute | What it does |
|---|---|---|
| `purge_evidence(text)` | `kb_worker` (and its owner) | runs as owner; on revoked evidence only, deletes the search entry, relations (of every generation), candidates and claim sets and sets `body` to `NULL` |
| `relation_identity_part(text)` | `kb_worker` (and its owner) | encodes one column for the identity hash of a relation, so the role that inserts relations can compute the generated column; reads nothing but its argument |
| `snapshots_take_generation` (trigger) | nobody calls it directly | runs as owner, because `kb_api` cannot update `repositories`; raises `repositories.last_generation` by one and gives the new snapshot that number. Two snapshots of one repository wait for each other on the repository row, so numbers follow the commit order without gaps |
| Other trigger and check functions (`acl_checks_fold_into_state`, `revocations_take_epoch`, `repositories_keep_epoch`, `repositories_keep_generation`, `evidence_basis_inherit_sensitivity`, `acl_push_sensitivity_down`, `acl_stricter`, `acl_sensitivity_rank`, `snapshots_keep_lifecycle`, `source_bindings_keep_identity`, `candidates_keep_until_revoked`, `array_has_no_duplicates`, `sync_cursors_keep_order`, append-only guards) | nobody calls them directly | fold permission checks into `acl_state`, and raise derived evidence to the sensitivity of its basis; take the next policy epoch and refuse any other change to it; refuse any change to the generation counter outside the snapshot trigger; allow only the snapshot state changes above, judged by the role of whoever makes the change; keep a binding's key and repository fixed; allow deleting candidates and claim sets only once their evidence is revoked; refuse duplicate list entries; start a binding's cursor at seq 1, move it by one, keep its ids fixed and set its time from the database clock; refuse changes to append-only rows |

`kb_owner` owns the schema and every table, so it holds every privilege. The triggers above stop it from changing the ledger, the lineage, a policy epoch, the generation counter or a snapshot's history by accident; as table owner it can still disable a trigger. The roles have no password in `scripts/db/init-roles.sql`, which is for local development and CI only.

## 繁體中文

以 migration 0001–0010 的實作為準（最早的 PR 是 #47–#51 和 #54；migration 0009 的同步游標和 migration 0010 的確切截止點是 #6），資料流向見本頁最上方的圖。

### 誰呼叫什麼

每個用戶端是 `api_clients` 裡的一列，用 bearer token 的 SHA-256 找出來。它的租戶、binding 或 repo 都從這一列讀出，不看請求內容。四種用戶端連資料庫時都是 `kb_api`：資料庫角色區分的是 API、worker 和 owner，四種用戶端之間由服務程式區分。

| 身分 | 綁定 | 端點 | 讀取（透過 `kb_api`） | 寫入（透過 `kb_api`） |
|---|---|---|---|---|
| Connector | 一個 binding | `POST /v1/ingest`、`POST /v1/checkpoint` | `source_bindings`、`repositories`（policy epoch）、`evidence`、`revocations`、`revoked_evidence`、`evidence_basis`、`claim_sets`、`relation_candidates`、`sync_cursors`（自己 binding 的那一列） | 新增 `evidence`、`acl_checks`、`evidence_basis`、`claim_sets`、`relation_candidates`、`outbox`（`index`）；新證據已在撤權範圍內時，另外新增 `revoked_evidence` 和 `outbox`（`purge`）；請求帶 `checkpoint` 而且有 `advance_to` 時，在批次的最後一個語句新增自己 binding 的 `sync_cursors` 資料列，或把它加一 |
| Reader | 一個 repo，以及允許的用途和收件對象 | `POST /v1/query` | `repositories`、`source_bindings`、`evidence`、`acl_state`、`evidence_search`、`revoked_evidence`、`snapshots`、`relations` | 無 |
| Policy | 一個 repo | `POST /v1/revoke` | `repositories`、`source_bindings`、`evidence`、`evidence_basis`、`revoked_evidence`、`revocations`（自己新增那一列的 `revocation_id`、`policy_epoch`） | 新增 `revocations`（trigger 會把 `repositories.policy_epoch` 加一）、`revoked_evidence`、`outbox`（`purge`） |
| Operator | 一個 repo | `POST /v1/rebuild` | `repositories`、`sync_cursors`、`source_bindings` | 在同一個交易裡新增 `snapshots` 一列 `building`（trigger 會取 `repositories.last_generation` 的下一號，`cutoff_seq` 由資料庫取）、把該 repo 的游標複製到 `snapshot_sources`，以及這一列的 `outbox` 工作 `build_snapshot`；整個交易期間持有該 repo 的排他鎖 |
| 組織管理者 | — | 無 | 還沒有端點，盤點和健康狀態都還沒做。 | — |
| `kb-worker` | — | outbox | `outbox`、`repositories`、`evidence`、`revoked_evidence`、`snapshots`、`claim_sets`、`relation_candidates` | `evidence_search`；正在建置的世代的 `relations`；把 `snapshots` 改成 `ready`；`outbox` 狀態；`purge_evidence()` 刪除已撤銷證據的衍生資料 |
| Owner | — | `kb-migrate`、SQL | 全部 | schema；`repositories`、`source_bindings`、`api_clients`（這三張表沒有端點可以寫）；封存和清除 `snapshots`（見[維運](operations.md#快照)） |

衍生證據（帶有 `derivation` 的項目）的敏感度不會低於它的任何一個基礎證據。實際生效的敏感度，也就是 `acl_state` 存的那個、每一次讀取和分享規則用的那個，是下面兩者中最嚴格的：項目自己記錄過的各級，以及基礎證據在整條衍生關係（不限層數）上各自生效的敏感度（`unknown` 和其他級別一樣，排在 `restricted` 那一級）。資料庫在寫入時就維護它：新增一條基礎關係時，衍生項目取基礎證據的級別；之後任何一個項目被收緊，同一個 transaction 裡就會推給所有由它衍生的項目。較寬鬆的檢查不會放寬任何東西，衍生項目也不會反過來收緊自己的基礎證據。所以連接器把 `restricted` 證據的摘要標成 `internal`，照樣拿不到摘錄；基礎證據事後被收緊，衍生證據的摘錄也立刻被擋下。撤銷基礎證據仍然會撤銷所有由它衍生的內容。只有敏感度會繼承，權限檢查的時間、`valid_to` 和 `expires_at` 不會。

同步游標。每個 binding 在 `sync_cursors` 最多有一列：`seq` 是它前進過幾次，`position` 是 connector 自己決定、服務不解讀的文字，1 到 1,024 個位元組。匯入請求可以帶 `checkpoint: {after, advance_to?}`。服務在 repo 的共用鎖之後、第一個項目之前，先取這個 binding 的 advisory lock，再鎖住游標那一列（每個帶 checkpoint 的請求，只檢查柵欄的也一樣，都在這個鎖排隊）；`after` 不等於那一列的 `seq`（沒有資料列算 0）時，回 `409 conflict`，不帶 `item`，什麼都不寫。有 `advance_to` 時，先寫項目，最後一個語句才把游標改成 `after + 1` 和那個 position，然後提交；游標寫入失敗，項目一起回滾，項目失敗，游標維持原樣。已撤銷的 binding 先回 `403`，不會去看游標，`POST /v1/checkpoint` 也一樣。請求帶了 checkpoint，回應才會帶 `checkpoint: {seq, position?}`；`POST /v1/checkpoint` 回傳呼叫者自己的游標，第一次前進之前是 `seq` 0、沒有 position。游標只記匯入進度，和權限無關（[ADR 0004](adr/0004-sync-cursors.md#繁體中文)）。

只有 reader 端點會回傳內容。reader 要通過第二次權限檢查和分享規則，才拿得到摘錄（[ADR 0003](adr/0003-permission-and-revocation.md#繁體中文)）。connector 和 policy 端點只回 ID、狀態和 policy epoch；重建端點回新的世代編號、狀態 `building`，以及它記下的游標（`sources`，內含 binding 名稱，所以只有維運人員拿得到）。

重建請求要帶 repo 和程式碼版本（必填），binding 可以不帶。帶了的 binding 只記在 `snapshots.requested_binding`，不會縮小建置範圍：worker 一律建整個 repo。請求裡的原因不儲存，也不寫進 log。

世代的截止點是一個編號，不是時間。重建的交易先取得 repo 的排他 advisory lock（撤權用的同一把）：它會等所有進行中的批次提交，並把之後才來的批次擋在外面，直到重建提交。接著新增快照的 insert 會取 sequence `ingest_seq` 的下一個值當作 `cutoff_seq`，並把該 repo 所有 binding 的游標複製到 `snapshot_sources`。每個寫入者在第一次 insert 之前都會取得 repo 的共用鎖，`evidence` 和 `claim_sets` 的每一列在新增時，會從同一個 sequence 取自己的 `ingest_seq`。所以該 repo 編號不超過 `cutoff_seq` 的每一列都已提交，之後寫入的列編號一定更大，每個游標就是其列都在截止點之前的最後一個批次的游標：游標和它的項目是一起提交的，所以一定同時在世代裡，或同時不在。指定世代的查詢，除了原本就有的時間限制，也不會讀到 `ingest_seq` 高於該世代 `cutoff_seq` 的證據（[ADR 0005](adr/0005-exact-snapshot-cutoff.md#繁體中文)）。`recorded_at` 仍然是匯入交易開始的時間（取到秒），用來顯示和做 `as_of`。沒有游標的 binding 在 `snapshot_sources` 沒有資料列，和 `sync_cursors` 一樣：沒有資料列就是 `seq` 0。migration 0010 之前建的世代在這張表沒有資料。

worker 依截止點之前已存的宣告建出一個世代的關係邊：每筆 `ingest_seq` 不超過世代 `cutoff_seq`、且沒有撤銷的證據，取 `ingest_seq` 同樣不超過它的最新宣告集合。有位置的邊，只有版本等於快照的 `git_sha` 才算；沒有位置的邊一律算。同一條邊有多種寫法時只留一筆：信心最高的優先，其次是解析方式最可靠的。建完之後，worker 先取得 repo 的共用鎖，清掉這個世代裡、建置期間撤銷的證據，再把快照改成 `ready`。ready 的世代不會再多出關係邊，但撤權的 purge 仍會從所有世代刪掉已撤銷證據的關係邊。

reader 查詢指定物件時，也會拿到它讀取的世代中相隔一步的證據，最多 50 筆：邊從查詢的物件出發時，附上它指向物件的證據；邊指向查詢的物件時，附上引用這條邊的證據。邊本身也要算數：引用這條邊的證據，要和 reader 拿到的其他證據一樣通過讀取檢查（租戶、時間窗、保存期限、權限檢查的時效、撤權、用途），但這一步不含用新時鐘做的第二次檢查；透過邊找到的證據也一樣。邊從查詢的物件出發時，這筆證據還要通過對這次請求收件對象的分享規則（敏感度允許摘錄、至少有一個收件對象，收件對象是模型時，binding 要開 `external_model` 且列出該區域）。否則回覆會把只有這筆證據才寫得出的關聯，告訴不該知道的收件對象。分享規則在讀這些邊的查詢裡、套用上限之前就先檢查：只追通過規則的前 1,000 筆邊證據（依證據 ID 排序），不通過的不計入。通過規則的超過 1,000 筆時，其餘的邊不追，回覆帶缺口 `relations_truncated`，所以缺口不會取決於收件對象不該知道的邊。沒有收件對象的查詢不會沿著出發的邊走，也不讀這些設定，不回缺口。所有邊都不通過時，指到的證據就不回，也不帶缺口。承載每條出發邊的證據，會和回覆的列一起用新時鐘再檢查一次，並採用當下的分享設定：鄰居只在至少一條邊的證據仍然兩者都通過時才保留，否則丟掉；若第二次檢查丟掉的只有這些，缺口是 `permission_unverified`。經由邊找到的程式碼證據，版本必須等於這個世代建置時的版本。

### 資料庫權限

整理自 migration 0001–0010 的 `GRANT` 語句。`PUBLIC` 在資料表和函式上都沒有權限；資料庫層級的撤權是部署步驟 1 的工作（見[維運](operations.md#部署)），不在 migration 裡。「指定欄位」表示只授權部分欄位：沒列的欄位由資料庫填（ID、`recorded_at`、撤權的 `policy_epoch`、outbox 的 `state`、快照的世代編號、狀態、截止時間和各個時間），呼叫端不能自己指定。

| 資料表 | `kb_api` | `kb_worker` | 權限以外的保護 |
|---|---|---|---|
| `repositories` | SELECT | SELECT | `policy_epoch` 只能由 `revocations` 上的 trigger 加一；`last_generation` 只能由 `snapshots` 上的 trigger 加一 |
| `source_bindings` | SELECT | — | `binding_key` 和 `repository_id` 不能改 |
| `api_clients` | SELECT | — | 只存 token 雜湊；`kind` 只能是 `connector`、`reader`、`policy` 或 `operator` |
| `evidence` | SELECT、INSERT（指定欄位，不含 `recorded_at`、`ingest_seq`） | SELECT | `kb_api` 只能新增，應用程式角色都不能修改或刪除（沒有 trigger，owner 仍然可以）；只有 `purge_evidence()` 會把 `body` 設成 `NULL` |
| `acl_checks` | SELECT、INSERT（指定欄位，不含 `recorded_at`） | — | `kb_api` 只能新增，應用程式角色都不能修改或刪除（沒有 trigger，owner 仍然可以） |
| `acl_state` | SELECT | — | 只由 `acl_checks` 和 `evidence_basis` 上的 trigger 寫入（見上方衍生證據的敏感度） |
| `outbox` | INSERT（`repository_id`、`kind`、`evidence_id`、`generation`） | SELECT、UPDATE（`state`、`attempts`、`available_at`、`last_error_code`、`updated_at`） | `build_snapshot` 工作只指定世代、不指定證據，其他工作正好相反；每個世代只有一個建置工作；`last_error_code` 只放簡短代碼，不放來源文字 |
| `evidence_search` | SELECT | SELECT、INSERT、UPDATE（`tsv`、`indexed_at`） | — |
| `relations` | SELECT | SELECT、INSERT | 邊的識別值是資料庫用各欄位算出的 SHA-256，同一個 repo 的同一個世代裡不能重複；位置欄位要嘛全有、要嘛全空；應用程式角色都不能刪除，只有 `purge_evidence()` 會刪 |
| `snapshots` | SELECT、INSERT（`repository_id`、`git_sha`、`requested_binding`） | SELECT、UPDATE（`state`、`published_at`） | 世代編號由 trigger 給，`cutoff_seq` 由資料庫取（`ingest_seq` 的下一個值：`kb_api` 可以用這個 sequence，但不能自己挑編號）；建置依據的欄位（包括 `cutoff_at` 和 `cutoff_seq`）不能改；狀態只能 `building` → `ready`（`kb_worker` 的成員，`published_at` 同時由資料庫填上）、`building` 或 `ready` → `fenced`、`fenced` → `purged`（`kb_owner` 的成員，而且不是 `kb_worker` 的成員）；不能 DELETE、TRUNCATE，owner 也一樣 |
| `snapshot_sources` | SELECT、INSERT | — | 世代的游標，重建建立世代時從 `sync_cursors` 複製而來；不能 UPDATE、DELETE、TRUNCATE，owner 也一樣；每一列都是真實的游標值（`seq` 至少 1，位置 1 到 1,024 個位元組），每個 binding 在每個世代最多一列 |
| `revocations` | SELECT（`reason` 以外）、INSERT（指定欄位，不含 `policy_epoch`、`recorded_at`） | — | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣；每一列是 binding 撤權、物件撤權或刪除墓碑（`target`，見 [ADR 0006](adr/0006-delete-tombstones.md)） |
| `revoked_evidence` | SELECT、INSERT | SELECT | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣 |
| `evidence_basis` | SELECT、INSERT | — | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣 |
| `claim_sets` | SELECT、INSERT（指定欄位，不含 `recorded_at`、`ingest_seq`） | SELECT | 不能 UPDATE、TRUNCATE；證據撤銷後才能 DELETE |
| `relation_candidates` | SELECT、INSERT（指定欄位，不含 `candidate_pk`） | SELECT | 不能 UPDATE、TRUNCATE；證據撤銷後才能 DELETE |
| `sync_cursors` | SELECT、INSERT（`binding_id`、`repository_id`、`seq`、`position`）、UPDATE（`seq`、`position`） | — | 第一列的 `seq` 是 1，之後每次更新都加一，任何角色都一樣；ID 不能改；`updated_at` 由資料庫時鐘填；`position` 是 1 到 1,024 個位元組；任何角色都不能 DELETE、TRUNCATE，只有 DDL（停用 trigger）才能繞過 |

| 函式 | 誰能執行 | 做什麼 |
|---|---|---|
| `purge_evidence(text)` | `kb_worker`（以及函式擁有者） | 以擁有者身分執行；只處理已撤銷的證據，刪除搜尋索引、關係邊（所有世代）、候選邊和宣告集合，並把 `body` 設成 `NULL` |
| `relation_identity_part(text)` | `kb_worker`（以及函式擁有者） | 把一個欄位編碼成關係邊識別值的一段，新增關係邊的角色才算得出這個自動產生的欄位；除了參數，什麼都不讀 |
| `snapshots_take_generation`（trigger） | 不直接呼叫 | 以擁有者身分執行，因為 `kb_api` 不能修改 `repositories`；把 `repositories.last_generation` 加一，當成新快照的世代編號。同一個 repo 的兩個快照會在 repo 那一列互相等待，所以編號依提交順序排列，不會跳號 |
| 其他 trigger 和檢查函式（`acl_checks_fold_into_state`、`revocations_take_epoch`、`repositories_keep_epoch`、`repositories_keep_generation`、`evidence_basis_inherit_sensitivity`、`acl_push_sensitivity_down`、`acl_stricter`、`acl_sensitivity_rank`、`snapshots_keep_lifecycle`、`source_bindings_keep_identity`、`candidates_keep_until_revoked`、`array_has_no_duplicates`、`sync_cursors_keep_order`、只能新增的保護） | 不直接呼叫 | 把權限檢查併進 `acl_state`，並把衍生證據提高到基礎證據的敏感度；取下一個 policy epoch，其他方式都不能改它；世代計數器只能由快照的 trigger 改；快照狀態只能照上表變化，依變更者所屬的角色判斷；binding 的 key 和所屬 repo 不能改；證據撤銷後才能刪候選邊和宣告集合；清單不能有重複項目；游標從 seq 1 開始、每次加一，ID 不能改，時間由資料庫時鐘填；拒絕修改只能新增的資料列 |

`kb_owner` 擁有 schema 和所有資料表，所以有全部權限。上面的 trigger 可以防止它不小心改到撤權紀錄、衍生關係、policy epoch、世代計數器或快照的歷史；但身為資料表擁有者，它還是能停用 trigger。`scripts/db/init-roles.sql` 建立的角色沒有密碼，只供本機開發和 CI 使用。
