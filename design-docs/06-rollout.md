# Rollout and reuse · 擴大導入與重用

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Operations

**維運與成本** · [#17](https://github.com/libterty/knowledge-platform/issues/17) · P4

Instrument the first GitHub pilot. Compare one small repo, a large monorepo and many small repos. For each binding record sync lag, gaps, last published SHA, permission age, queue depth, purge backlog and recovery time. Track p95 query latency, citation accuracy and costs for initial build, updates, rebuild and review separately. Use opaque IDs in logs.

從 GitHub 試點開始，分別測試小型 repo、大型 monorepo 和大量小型 repo。每個綁定記錄同步延遲、缺口、已發布 SHA、上次驗權時間、佇列長度、待清除量與復原時間。另計查詢 p95、引用正確率和初建、更新、重建及審查成本。日誌只用代碼識別。

| Trigger | Owner and response | 恢復條件 |
|---|---|---|
| Stale permissions | Security owner blocks affected reads and invalidates grants | 重新核對來源權限並通過拒讀測試 |
| Corrupt generation | Operator isolates the affected binding and rebuilds beside the old one | 核對清單、重播撤權並比對重建結果 |
| Quota exceeded | Operator pauses backfill and reserves capacity for revocation | 恢復額度後從進度點續跑，確認其他 repo 正常 |
| Review quality drop | Client owner disables the adapter | 重新比較同一組樣本並通過原訂門檻 |

Freeze targets before expanding a cohort. Any disclosure stops rollout. Rehearse recovery from backup, customer offboarding and selective shutdown before the next batch.

擴大導入前先訂好門檻。任何越權輸出都要停止擴大。下一批上線前演練備份還原、客戶退場和單一來源停用。

## Sharing

**跨庫契約** · [#18](https://github.com/libterty/knowledge-platform/issues/18) · P4

Register a directional grant with both owners, contract version, fields, consumer, purpose, audience and expiry. Verify each hop and cap depth and fan-out. Record which version is in development, released and deployed. Matching names alone cannot establish a dependency.

由雙方負責人核准單向分享，記錄契約版本、欄位、使用端、用途、讀者與期限。逐段驗權，限制追查深度和分支數。區分開發中、已發布和已部署的版本，不能只憑名稱推定依賴。

A shares event v2 with B. B shares its own report with C. C cannot read A through B. If A revokes the grant, remove dependent results from B immediately. Without an authorized view of B, A can only flag a local compatibility question.

A 把事件 v2 分享給 B，B 另把自己的報表分享給 C。C 不能透過 B 讀取 A 的資料。A 撤權時立即停用 B 的衍生結果。若 A 無權查看 B，只能提醒確認本地契約的相容性。

## Pull requests

**自動審查** · [#19](https://github.com/libterty/knowledge-platform/issues/19) · P4

Run scheduling outside the read-only CLI. Deduplicate on repository, PR, base, head and policy version. Cancel obsolete jobs. Recompute the affected subgraph and unresolved findings. A changed base or policy requires scope evaluation again. External forks receive no private context, write token or internal credentials.

由獨立服務排程，CLI 維持唯讀。依 repo、PR、base、head 與政策版本去重。新提交抵達就淘汰舊任務，重查受影響範圍與未解問題。基準版本或政策變更時重新計算範圍。外部 fork 不提供私有知識、寫入權杖或內部憑證。

Keep a stable finding ID and prepare a draft with evidence, location, consequence and suggested check. Publishing requires separate owner authorization and a fresh head and audience check. A superseded job must never publish.

每個問題保留固定 ID，草稿附證據、位置、影響與建議檢查方式。發布需另行授權，送出前再核對最新提交和受眾。已過期的任務不得發布。

## Feedback

**回饋與規則** · [#20](https://github.com/libterty/knowledge-platform/issues/20) · P4

Link a human verdict to the finding and revision. Distinguish a false positive, duplicate, accepted risk, preference and unknown outcome. Silence or a merge leaves the outcome unknown. Repeated evidence can propose a rule with scope, owner, positive and negative examples, expiry and source references.

人工判定要連回問題與程式版本，區分誤報、重複、接受風險、偏好與未知。沒有回覆或 PR 合併都不代表認同。累積足夠證據後才提案，列明範圍、負責人、正反例、期限與出處。

Replay against the baseline, compare old and new outputs in parallel and require owner approval. A preference cannot suppress a security or correctness check. Start within one repo. Expire or revoke the rule when supporting evidence is withdrawn.

先重播基準案例，再並行比較新舊結果。負責人核准後才在單一 repo 生效。偏好不得停用資安或正確性檢查。依據失效時撤回規則。

## Reuse

**獨立部署** · [#21](https://github.com/libterty/knowledge-platform/issues/21) · P4

Deploy a read-only architecture lookup with a distinct client identity. Call the [same API](03-query.md#retrieval) with purpose `onboarding`, an approved audience and a module name. Return the module's callers, decision dates and authorized runbooks. No clone, diff, PR or review package is required.

用獨立身分部署唯讀架構查詢工具。以 `onboarding` 用途、核准受眾和模組名稱呼叫相同 API，回傳呼叫端、決策日期與可讀的操作手冊。無須下載 repo，也不依賴 diff、PR 或審查工具。

Run both clients against the same snapshot with different readers. Disable review and repeat the onboarding query. Revoke a source and verify both clients drop it. Upgrade the platform with the older client still running, then roll back and repeat the permission checks.

讓兩個使用端以不同讀者查詢同一快照。停用審查工具後重試新人導覽，再撤銷來源並確認兩端都不再引用。保留舊使用端，演練平台升級與回退，每次都重跑權限檢查。
