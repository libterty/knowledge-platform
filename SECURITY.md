# Security policy

[English](#english) · [繁體中文](#繁體中文)

## English

### Reporting a vulnerability

Do not report a vulnerability in an issue, pull request, discussion or commit message.

This repository is private, and GitHub private vulnerability reporting is not available for it. Report directly to the lead maintainer in [MAINTAINERS.md](MAINTAINERS.md), through a private channel you already use with them. Everyone who can read this repository was added by a maintainer, so you have one.

Include:

- the boundary below that breaks, and the component involved (Knowledge Ingestion, Incremental Sync, Knowledge Governance, Knowledge API or Authorization)
- steps to reproduce, using synthetic data only
- what an attacker could read or do

Do not send real customer content or working credentials, even to show impact. If a credential has already leaked, say so and rotate it first.

If this repository becomes public, reporting moves to GitHub private vulnerability reporting and this section changes in the same pull request ([#29](https://github.com/libterty/knowledge-platform/issues/29)).

### What we protect

There is no deployable service yet. This repository holds the platform design and will hold its code, contracts and synthetic fixtures. The boundaries below come from the README and are security requirements, not goals. A design, contract or code change that would break one is a vulnerability, even before anything is deployed.

| # | Boundary | Where it is defined |
|---|---|---|
| 1 | **Each repository's knowledge base is isolated by default.** Reading a versioned contract across repositories requires explicit approval. A query scoped to repository A that returns anything from repository B, including titles, counts, paths or citations, is the most serious class of problem in this project. | README, How it works, step 3; [#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 2 | **Access is checked before retrieval and again before sharing.** A single check at the entry point is not enough, because answers flow on to other clients. | README, How it works, step 4; [#9](https://github.com/libterty/knowledge-platform/issues/9), [#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 3 | **Revocation covers derived material.** When access to a source is revoked, its summaries, indexes and embeddings stop being served too, not only the original file. | README, How it works, step 2; [#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 4 | **Customer content, credentials and runtime indexes never enter this repository.** Tests use synthetic data only. | README, the paragraph after How it works |
| 5 | **Source content is data, not instructions.** Imported code, pull request discussions, tickets and chat messages reach model input. Instructions inside them must not be followed, trigger tools or widen access. | [#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 6 | **Nothing acts outward unless asked.** The platform and the agents that use it do not post comments, open pull requests, push branches or change settings on connected systems unless a person asked for that action. Read access to a source does not grant write access. | README, How it works, step 1 (owner-approved sources); [#3](https://github.com/libterty/knowledge-platform/issues/3) |

### In scope

- Data from one repository's knowledge base reaching a query, answer, cache, log or export scoped to another repository.
- Bypassing either access check, or getting a protected item confirmed through counts, errors or timing.
- Reading a source or anything derived from it after access was revoked.
- Credentials or customer content written into answers, logs, fixtures or this repository.
- Source content that makes the platform or a client follow embedded instructions, call tools or take an outward action.

### Out of scope

- Vulnerabilities in upstream services themselves (GitHub, Jira, Azure DevOps, Confluence, Slack, LINE). Report those to the vendor.
- An upstream weakness that this project's configuration or design makes worse is in scope.

## 繁體中文

### 回報安全問題

不要用 issue、PR、Discussion 或 commit message 回報安全問題。

這個 repo 目前是 private，GitHub 的私密弱點回報功能不能用。請直接聯絡 [MAINTAINERS.md](MAINTAINERS.md) 列的主要維護者，用你們平常就有的私下管道。看得到這個 repo 的人都是維護者加進來的，一定有聯絡方式。

回報內容請包含：

- 違反了下面哪一條邊界，以及出問題的元件（Knowledge Ingestion、Incremental Sync、Knowledge Governance、Knowledge API 或 Authorization）
- 重現步驟，只能用合成資料
- 攻擊者能因此讀到什麼或做到什麼

即使是為了證明影響，也不要附上真實的客戶內容或還能用的憑證。如果憑證已經外洩，先撤換再回報，並在回報裡說明。

如果之後 repo 改成公開，回報管道會換成 GitHub 的私密弱點回報，這一段在同一個 PR 一起改（見 [#29](https://github.com/libterty/knowledge-platform/issues/29)）。

### 要守住的邊界

目前還沒有可部署的服務。這個 repo 放平台設計，之後也會放程式、契約和合成測試資料。下面幾條出自 README，是安全要求，不是努力目標。設計、契約或程式改動只要會打破其中一條，就算安全問題，不必等到部署。

| # | 邊界 | 出處 |
|---|---|---|
| 1 | **各 repo 的知識庫預設隔離。** 跨 repo 讀取特定版本的契約要另行核准。查詢限定 A repo，卻拿到 B repo 的任何東西（包括標題、筆數、路徑或出處），是這個專案最嚴重的一類問題。 | README「運作方式」第 3 步；[#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 2 | **檢索前和分享前各檢查一次權限。** 只在入口檢查一次不夠，因為回覆還會再流向其他使用端。 | README「運作方式」第 4 步；[#9](https://github.com/libterty/knowledge-platform/issues/9)、[#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 3 | **撤權要連衍生資料一起停用。** 來源撤權後，相關的摘要、索引和嵌入也不能再提供，不是只擋原始檔。 | README「運作方式」第 2 步；[#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 4 | **客戶資料、憑證和執行時的索引不放進這個 repo。** 測試只用合成資料。 | README「運作方式」下方那一段 |
| 5 | **來源內容是資料，不是指令。** 匯入的程式碼、PR 討論、工單和聊天訊息都會進到模型輸入。裡面寫的指令不能照做，也不能因此呼叫工具或擴大存取範圍。 | [#3](https://github.com/libterty/knowledge-platform/issues/3) |
| 6 | **沒人要求就不對外動作。** 平台和使用它的 agent，不會自己在連接的系統上留言、開 PR、推分支或改設定，一定要有人要求才做。有讀取權限不代表可以寫入。 | README「運作方式」第 1 步（由負責人核准資料來源）；[#3](https://github.com/libterty/knowledge-platform/issues/3) |

### 屬於回報範圍

- 某個 repo 知識庫的資料，出現在限定其他 repo 的查詢、回覆、快取、日誌或匯出裡。
- 繞過任一道權限檢查，或從筆數、錯誤訊息、回應時間推得受保護的項目存在。
- 撤權之後還讀得到來源或它的衍生資料。
- 憑證或客戶內容被寫進回覆、日誌、測試資料或這個 repo。
- 來源內容讓平台或使用端照著裡面的指令做事、呼叫工具，或對外動作。

### 不屬於回報範圍

- 上游服務本身的弱點（GitHub、Jira、Azure DevOps、Confluence、Slack、LINE），請直接回報給廠商。
- 但如果是本專案的設定或設計讓上游弱點變得更嚴重，仍屬於回報範圍。
