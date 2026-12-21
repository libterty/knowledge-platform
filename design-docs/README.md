# Platform design · 平台設計

[Architecture · 架構圖](../README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

**Proposal for review · 設計提案**

These documents describe the intended implementation. The issues track acceptance. Merging the design leaves the implementation work open.

這份提案說明各元件怎麼運作。實作與驗收由各張 issue 追蹤，合併文件後仍保留工作項目。

## First delivery · 第一版

Start with [#2](https://github.com/libterty/knowledge-platform/issues/2) and [#4](https://github.com/libterty/knowledge-platform/issues/4) in parallel. Pass [#3](https://github.com/libterty/knowledge-platform/issues/3) with synthetic data before connecting a real repository. Use GitHub alone through [#10](https://github.com/libterty/knowledge-platform/issues/10). Begin measuring [#17](https://github.com/libterty/knowledge-platform/issues/17) during that pilot. Later connectors, cross-repo access and automated review are independently opt-in.

先並行定義契約與準備基準案例，用合成資料驗證隔離後，再選一個經核准的 repo。第一版只接 GitHub，驗收時用同一個 PR 比較純本機與接入 KB 的結果。試點就開始量測維運成本。外部來源、跨庫分享和自動審查分別啟用。

## Runtime · 資料流

```mermaid
flowchart TD
    Owner[Owner] --> Policy[Scope and policy]
    Source[Approved source] --> Worker[Sync worker]
    Policy --> Worker
    Worker --> Store[Versioned evidence]
    Store --> Builder[Index builder]
    Builder --> Snapshot[Ready snapshot]
    Client[Client] --> Query[Query API]
    Policy --> Query
    Snapshot --> Query
    Query --> Check[Audience check]
    Policy --> Check
    Check --> Result[Evidence and gaps]
```

A source update builds a new snapshot before changing what readers see. A revocation blocks access immediately, even while indexes are rebuilding. The platform returns evidence. The client decides whether that evidence supports a finding.

一般異動等新快照完成後才切換。撤權則立即阻擋讀取，不等索引重建。平台回傳可查證的資料，使用端負責判斷是否構成問題。

## Implementation map · 實作對照

Each row links to one design section and its tracking issue. Follow the prerequisites when scheduling parallel work. An empty dependency column means work can start now.

每列對應一張 issue 和一個設計段落。前置欄位用來安排可平行的工作，破折號表示可以直接開始。

| Phase | Issue | Design · 設計 | Requires · 前置 | Delivery · 驗收重點 |
|---|---|---|---|---|
| P0 | [#2](https://github.com/libterty/knowledge-platform/issues/2) | [Service boundary · 資料模型與服務邊界](01-foundations.md#service-boundary) | — | Define stable IDs and evidence versions · 驗證兩個來源的同名工單不會互相覆寫 |
| P0 | [#3](https://github.com/libterty/knowledge-platform/issues/3) | [Isolation · 隔離與撤權](01-foundations.md#isolation) | [#2](https://github.com/libterty/knowledge-platform/issues/2) | Test access before and after revocation · 還原備份後也不能讀到已撤權的內容 |
| P0 | [#4](https://github.com/libterty/knowledge-platform/issues/4) | [Baseline · 評估基準](01-foundations.md#baseline) | — | Freeze paired cases and a historical cutoff · 以同一份變更重播正例與反例，排除未來資訊 |
| P1 | [#5](https://github.com/libterty/knowledge-platform/issues/5) | [Inventory · 組織盤點](02-github.md#inventory) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Approve repositories individually · 更名沿用識別碼，轉移後須重新核准 |
| P1 | [#6](https://github.com/libterty/knowledge-platform/issues/6) | [Synchronization · 同步與對帳](02-github.md#synchronization) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Replay from a durable checkpoint · 漏送、重送和中途失敗後，結果與重建一致 |
| P1 | [#7](https://github.com/libterty/knowledge-platform/issues/7) | [Code graph · 程式關係圖](02-github.md#code-graph) | [#5](https://github.com/libterty/knowledge-platform/issues/5) [#6](https://github.com/libterty/knowledge-platform/issues/6) | Compare incremental and clean builds · 同一版程式的全量與增量索引相符 |
| P1 | [#8](https://github.com/libterty/knowledge-platform/issues/8) | [Decisions · 決策與事件](02-github.md#decisions) | [#7](https://github.com/libterty/knowledge-platform/issues/7) [#6](https://github.com/libterty/knowledge-platform/issues/6) | Keep intent separate from observed behavior · 回退後仍可還原當時的決策和程式行為 |
| P1 | [#9](https://github.com/libterty/knowledge-platform/issues/9) | [Retrieval · 查詢契約](03-query.md#retrieval) | [#7](https://github.com/libterty/knowledge-platform/issues/7) [#8](https://github.com/libterty/knowledge-platform/issues/8) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Return bounded, authorized evidence · 每筆證據可追到指定版本，查無資料時不洩漏權限 |
| P1 | [#10](https://github.com/libterty/knowledge-platform/issues/10) | [Review adapter · 本機審查](03-query.md#review-adapter) | [#9](https://github.com/libterty/knowledge-platform/issues/9) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Compare offline and assisted review · 關掉服務仍可完成審查，對外草稿不含受限內容 |
| P2 | [#11](https://github.com/libterty/knowledge-platform/issues/11) | [Bindings · 來源綁定](04-sources.md#bindings) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#8](https://github.com/libterty/knowledge-platform/issues/8) | Resolve ownership and disputed claims · 沒有明確歸屬的內容先交給負責人確認 |
| P2 | [#12](https://github.com/libterty/knowledge-platform/issues/12) | [Jira · 需求與驗收](04-sources.md#jira) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Reconstruct criteria at review time · 後來新增的需求不影響先前的 PR |
| P2 | [#13](https://github.com/libterty/knowledge-platform/issues/13) | [Azure DevOps · 客戶環境](04-sources.md#azure-devops) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Keep restricted work items on site · 禁止外傳時，中央日誌也沒有客戶資料 |
| P2 | [#14](https://github.com/libterty/knowledge-platform/issues/14) | [Confluence · 架構文件](04-sources.md#confluence) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Track sections and restrictions across moves · 頁面移動後重新判斷權限，引用仍能定位 |
| P3 | [#15](https://github.com/libterty/knowledge-platform/issues/15) | [Slack · 討論串](05-conversations.md#slack) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Require a complete thread and owner review · 回覆不完整時保留缺口，不推測決議 |
| P3 | [#16](https://github.com/libterty/knowledge-platform/issues/16) | [LINE · 指定訊息](05-conversations.md#line) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Honor unsend before and after delivery · 先收到收回事件，後續重送也不能復原內容 |
| P4 | [#17](https://github.com/libterty/knowledge-platform/issues/17) | [Operations · 維運與成本](06-rollout.md#operations) | [#5](https://github.com/libterty/knowledge-platform/issues/5) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#10](https://github.com/libterty/knowledge-platform/issues/10) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Gate rollout on measured limits · 演練單一來源故障、停用和復原 |
| P4 | [#18](https://github.com/libterty/knowledge-platform/issues/18) | [Sharing · 跨庫契約](06-rollout.md#sharing) | [#9](https://github.com/libterty/knowledge-platform/issues/9) [#10](https://github.com/libterty/knowledge-platform/issues/10) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Verify direction, audience and deployed version · A 分享給 B 的內容不會自動傳到 C |
| P4 | [#19](https://github.com/libterty/knowledge-platform/issues/19) | [Pull requests · 自動審查](06-rollout.md#pull-requests) | [#10](https://github.com/libterty/knowledge-platform/issues/10) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#4](https://github.com/libterty/knowledge-platform/issues/4) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Discard stale jobs and prepare drafts · 新提交取代舊任務，預設不發送留言 |
| P4 | [#20](https://github.com/libterty/knowledge-platform/issues/20) | [Feedback · 回饋與規則](06-rollout.md#feedback) | [#19](https://github.com/libterty/knowledge-platform/issues/19) [#8](https://github.com/libterty/knowledge-platform/issues/8) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Replay and roll back scoped rules · 撤回規則後可重現舊版結果 |
| P4 | [#21](https://github.com/libterty/knowledge-platform/issues/21) | [Reuse · 獨立部署](06-rollout.md#reuse) | [#10](https://github.com/libterty/knowledge-platform/issues/10) [#9](https://github.com/libterty/knowledge-platform/issues/9) [#17](https://github.com/libterty/knowledge-platform/issues/17) | Query without a pull request · 停用審查工具後，架構查詢仍能獨立使用 |

## Decisions before the pilot · 試點前待確認

- **Repository owner** — Select the pilot, approved sources, history depth and expected answers. 由專案負責人確認試點、來源、歷史範圍和預期答案。
- **Security owner** — Approve deployment region, identity mapping, retention, model access and revocation tests. 由資安負責人確認部署地點、帳號對應、保存期限、模型存取和撤權測試。
- **Platform owner** — Set latency, recovery and cost limits from the baseline. 由平台負責人依實測訂定延遲、復原時間與成本上限。
