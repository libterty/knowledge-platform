# Knowledge API · 查詢與審查

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Retrieval

**查詢契約** · [#9](https://github.com/libterty/knowledge-platform/issues/9) · P1

Proposed read-only operation `POST /v1/query`. Authentication supplies the principal and tenant. The service verifies the requested repo, client, purpose and audience against current policy. An authorized label such as `self` cannot be reused for a PR audience. The example uses a synthetic revision.

建議以 `POST /v1/query` 查詢，身分和租戶由驗證機制提供。伺服器逐一核對 repo、使用端、用途和接收者。個人查詢的權限不能直接用來產生 PR 留言。以下使用合成版本。

```json
{
  "repo": "repo-17",
  "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "as_of": "2026-01-05T00:00:00Z",
  "purpose": "review",
  "audience": "self",
  "symbols": ["OrderCreated.orderId"],
  "max_excerpt_chars": 800,
  "deadline_ms": 650
}
```

```json
{
  "snapshot": "repo-17/g8",
  "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "complete": false,
  "gaps": ["partial_history"],
  "items": [{
    "id": "ev-42-v3",
    "reason": "linked_requirement",
    "locator": "https://tracker.example.invalid/issues/42?rev=3",
    "excerpt": "Keep the old field through the transition.",
    "recorded_at": "2026-01-04T09:00:00Z"
  }]
}
```

1. Resolve the exact revision and cutoff. Restrict candidates by current permissions and historical validity. If the revision is missing, return a coverage gap without substituting the default branch.
2. Follow exact links and direct readers, then bounded graph neighbors and text matches. Rank by revision match, proximity, approval and freshness. Break ties by stable evidence ID. Keep conflicting evidence or mark the result incomplete.
3. Deduplicate, enforce the combined excerpt budget and recheck authorization. Return only safe gap descriptions. An inaccessible object and a nonexistent one both return the same empty result. Ignore stale caches when access cannot be verified.

先依指定版本、查詢時間和目前權限篩選。缺少指定版本就回報缺口。先找明確連結和直接使用端，再查有限層數的關係和全文。依版本、距離、核准狀態和時效排序，同分時用證據 ID 決定順序。保留衝突證據，無法容納時標記不完整。去重後限制節錄總字數，輸出前再次核對權限。不可讀與不存在的物件回傳相同空結果，不揭露隱藏來源的名稱、數量或存在與否。

## Review adapter

**本機審查** · [#10](https://github.com/libterty/knowledge-platform/issues/10) · P1

Keep the adapter in [repo-context-review](https://github.com/libterty/repo-context-review). A trusted user or administrator explicitly enables the endpoint. Without that setting there is no network request or additional installation. Send permitted identifiers only. Keep the diff, credentials, staged edits and working tree local.

介接程式放在審查工具。只有使用者或管理端能指定服務位置，預設不連網，也不用另裝服務。只送出核准的識別資訊，差異內容、憑證、暫存區與未提交修改留在本機。

| Command | Query | 本機核對 |
|---|---|---|
| `map` | Module and ownership at a revision | 依本機目錄標示缺少的模組 |
| `trace` | Upstream and downstream evidence | 逐段核對呼叫與資料流，排除同名誤判 |
| `review` | Changed contracts, tests and decisions | 比對前後行為，檢查雙讀、既有防護與反例 |

For `orderId`, inspect unchanged consumers before drafting a finding. A reader that accepts both names clears the warning. For a confirmed break, cite the failing reader and affected line, using base for a deletion. Regenerate the outward draft using only evidence allowed for every recipient. Keep the internal report separate and posting off.

審查欄位更名時，先查未修改的讀取端。支援雙讀就排除疑慮。若確認不相容，附上讀取端與受影響行號，刪除行定位在舊版。內部報告與對外草稿分開產生，草稿只能用全體接收者可見的證據，預設不送出。

On timeout, incompatible version, denied access or quota exhaustion, discard unusable context and finish locally. State what was checked without inferring protected content. Compare both modes against the [baseline](01-foundations.md#baseline).

逾時、版本不合、拒讀或超過額度時，捨棄不可用的資料，改以本機完成審查。報告列出實際查證範圍，再用相同的基準比較兩種模式。
