# Foundations · 架構與權限

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Service boundary

**資料模型與服務邊界** · [#2](https://github.com/libterty/knowledge-platform/issues/2) · P0

Start with one deployable application, a worker process and a relational database. Run the API and workers with separate identities. A transactional outbox lets a worker resume after a crash. Store graph edges as indexed rows and start with exact lookup and full-text search. Add another index only if the [baseline](#baseline) shows a measurable gain. A shared installation reduces maintenance. A customer-hosted installation keeps storage, processing, credentials and logs inside the allowed region, at the cost of separate upgrades and recovery drills.

第一版建議用同一套程式分別執行 API 與背景工作，各自使用獨立身分。關係式資料庫保存來源進度、證據和關係，待處理事件與資料一起寫入。先採精確查詢與全文搜尋，等基準測試確認效益再增加索引。共用部署可減少維運工作。若資料不得外傳，整套服務、儲存、憑證、模型與日誌都留在客戶環境，另行安排升級與復原演練。

| Record | Identity and responsibility | 用途 |
|---|---|---|
| Repository | tenant + org + provider instance + stable repo ID | 名稱可改，移轉需重新授權 |
| SourceBinding | repository + binding ID + configuration version | 核准範圍、擁有者、用途、區域及保存期限 |
| Evidence | binding + object type + native ID + revision + fragment | 出處、摘要值、取得時間、有效期間、敏感分級及權限版本 |
| Claim | scoped ID + version + supporting evidence IDs | 判斷、狀態、覆核人、產生版本及取代關係 |
| Relation | snapshot + typed endpoints + evidence ID | 方向、位置、辨識方法和可信程度 |
| Snapshot | repository + immutable generation | Git SHA、各來源進度和索引版本 |
| Policy | scope + increasing epoch | 身分、用途、接收者、保存與模型限制 |

An importer may append revisions through `ingest`. A policy worker can `revoke` a binding or object. An operator can request `rebuild` into a fresh generation. Only the reader endpoint exposes content. Use major versions for breaking changes. Accept additive response fields, reject unknown major versions and test a parallel rebuild before switching readers.

匯入端只能新增核准範圍內的版本。授權服務負責撤權，維運者可要求重建。使用端只透過查詢介面讀取內容。新增回應欄位時舊版可以略過，遇到不支援的主版本就停止查詢。資料結構升級先並行重建，核對後才切換讀取版本。

**Synthetic example · 合成範例**

```json
{
  "schema": "evidence/v1",
  "scope": ["tenant-a", "org-a", "git-a", "repo-17"],
  "binding": "tracker-east",
  "object": ["issue", "42", "3", "acceptance"],
  "evidence_id": "ev-42-v3",
  "locator": "https://tracker.example.invalid/issues/42?rev=3",
  "valid_from": "2026-01-03T00:00:00Z",
  "recorded_at": "2026-01-04T09:00:00Z",
  "policy_epoch": 7
}
```

This excerpt illustrates identity and time. An issue with ID 42 at `tracker-west` is a different record. A replay on January 3 cannot see the record captured on January 4.

範例只列出識別與時間欄位。另一個來源的同號工單是獨立紀錄。即使條件在 1 月 3 日生效，重播當天的查詢也看不到 1 月 4 日才取得的資料。

## Isolation

**隔離與撤權** · [#3](https://github.com/libterty/knowledge-platform/issues/3) · P0

Bind the authenticated subject to a verified identity per provider. Derive the allowed scope on the server. Apply the intersection of repository access, source object permissions, purpose, processing location and every intended recipient. A model endpoint counts as a recipient. Refuse protected data if any check is unknown or stale. Treat imported text as untrusted evidence and never execute instructions in it.

伺服器依已驗證的身分判定可讀範圍，跨系統帳號不得只靠 email 配對。repo、來源物件、用途、處理地點與所有接收者都要符合授權，模型服務也算接收者。權限不明或過期就拒絕提供受限資料。匯入內容只當證據，不能觸發工具或更改規則。

| Principal | Allowed | 禁止事項 |
|---|---|---|
| Org operator | Inventory and health by scope | 管理權不直接授予內容讀權 |
| Connector | Read bound source and append revisions | 不得列舉其他綁定或查詢使用者資料 |
| Reader | Query authorized evidence for a declared purpose | 不能自行指定身分或放寬接收者範圍 |
| Publisher | Recheck audience against approved evidence | 不得沿用私人查詢結果直接發布 |

Partition database rows, object keys, indexes, queues, exports and backups by stable scope. Include snapshot, policy epoch, purpose and audience in cache keys. Filter before retrieval and recheck before release. Mixed summaries inherit every input restriction. An epoch change blocks old reads, including in-flight responses. Then follow reverse lineage to purge derived records, snippets and managed exports. Restore in quarantine and replay the revocation ledger before serving.

資料列、物件、索引、佇列、匯出和備份依範圍分區。快取鍵另含快照、權限版本、用途與受眾。檢索前先過濾，輸出前再確認。多來源摘要繼承每一筆限制。撤權先升級權限版本，阻擋舊快取與執行中的回應，再依來源關係清除衍生資料和受管副本。備份還原時先隔離，重播撤銷紀錄後才能開放。

Test two tenants, two repos with the same names, an expired grant and a warm cache. Compare denied and missing responses including counts, titles and citations. Record opaque IDs and outcomes only. See [OWASP authorization guidance](https://cheatsheetseries.owasp.org/cheatsheets/Authorization_Cheat_Sheet.html).

驗證跨租戶、同名 repo、授權到期和快取命中。拒讀與不存在的回應應一致，包含數量、標題和引用。稽核只記代碼與判定結果。

## Baseline

**評估基準** · [#4](https://github.com/libterty/knowledge-platform/issues/4) · P0

Freeze the diff, source snapshots, caller, audience, evaluation time, model and instructions. Compare local only, local plus code graph, then graph plus approved decisions. Label expected findings and citations before running. Exclude evidence recorded after the cutoff. Keep current access checks even for a historical replay.

固定差異、來源快照、查詢者、接收者、評估時間、模型與指令。先標註預期結果，再比較純本機、加入程式圖，以及再加入決策紀錄三組。排除截止後才取得的資料，歷史重播仍依目前權限查詢。

| Fixture | Expected result | 驗收方式 |
|---|---|---|
| Old reader only | Report the incompatible field change | 引用未改動的讀取端與測試 |
| Dual reader | Suppress the warning | 確認兩個欄位都可讀，記錄排除理由 |
| Future repair | Ignore the later fix | 截止日前後各重播一次 |
| Revoked source | No derived evidence | 用舊快取與還原後的索引重測 |

Track precision, recall, false positives per PR, citation accuracy, p95 latency and cost per run with sample counts. Reject any unauthorized disclosure or future citation. Agree other thresholds before the pilot. If quality regresses, disable the adapter while keeping the baseline reproducible.

記錄樣本數、精確率、召回率、每個 PR 的誤報、引用正確率、延遲與成本。越權和引用未來資料都必須為零。其餘門檻在試點前訂定，品質下降就關閉介接功能，保留可重播的基準。
