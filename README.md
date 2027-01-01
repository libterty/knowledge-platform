# Knowledge Platform

[English](#english) · [繁體中文](#繁體中文) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1) · [Design docs](design-docs/README.md)

Knowledge Platform is a proposed service for building a separate, versioned knowledge base for each repository. Its first client is [repo-context-review](https://github.com/libterty/repo-context-review).

每個 repo 都有自己的知識庫，讓工程師能從程式碼追到相依關係、需求和設計決策。以下是規劃中的架構，目前還沒有可部署的服務。

```mermaid
flowchart TD
    GH[GitHub] --> ING
    J["Jira / Azure DevOps"] --> ING
    C[Confluence] --> ING
    S["Slack / LINE"] --> ING

    subgraph KB["Independent Knowledge Platform"]
        ING[Knowledge Ingestion] --> SYNC[Incremental Sync]
        SYNC --> GOV[Knowledge Governance]
        GOV --> A[(Repo A KB)]
        GOV --> B[(Repo B KB)]
        GOV --> D[(Repo C KB)]
        A --> API[Knowledge API]
        B --> API
        D --> API
        ACL[Authorization] --> API
    end

    API --> R["repo-context-review"]
    API --> AG[AI Coding Agents]
    API --> ON[Onboarding]
    API --> QA[Internal Knowledge Search]
```

## English

When an event field changes from `orderId` to `order_id`, which readers still expect the old name? The platform should trace the relevant code at the requested revision, find the decision behind the change and return evidence the reader can open. If a consumer accepts both names, the reviewer can dismiss the warning.

### How it works

1. **Connect a repository.** An owner selects the repository and approved sources. Start with GitHub code, pull requests, issues and architecture decisions.
2. **Keep evidence current.** Each connection has its own sync position. Reconcile missed updates where possible, mark gaps and invalidate derived material when access changes.
3. **Decide what applies.** Preserve source revisions and distinguish verified decisions from suggestions. Keep every repository isolated. Sharing a versioned contract requires explicit permission.
4. **Answer a scoped question.** Check access before retrieval and again before sharing. Return citations, freshness and gaps. The same API can later support coding agents, onboarding and internal search.

Authorization applies throughout the pipeline. The three stores illustrate logical isolation. This repository holds the platform design and will house code, contracts and synthetic fixtures. Keep customer content, credentials and runtime indexes in their approved environments.

The first milestone is a GitHub-only comparison of local and KB-assisted review. The review tool stays usable offline. Jira, Azure DevOps, Confluence and selected Slack or LINE discussions come later.

Decisions already made are recorded as ADRs: the [standalone service](design-docs/adr/0001-standalone-kb-service.md), the [versioned contract](design-docs/adr/0002-versioned-contract.md) and [permission checks and revocation](design-docs/adr/0003-permission-and-revocation.md). The [data flow](design-docs/data-flow.md) shows who reads and writes which data. [Operations](design-docs/operations.md) covers deployment, migrations, rollback and backup.

### Snapshots

An operator asks for a rebuild (`POST /v1/rebuild`, with a repository and a code revision). The service numbers a new generation of the repository's relation graph and a worker builds it from the claims stored up to that moment, so a query can later repeat against the same generation. A reader pins a generation with `snapshot` or `revision`; a pinned query never reads past the generation's cutoff, still checks current permissions, and a revoked item disappears from it at once. A generation that is still building, missing, or for another revision answers with a gap, and a fenced or purged one answers with `snapshot_fenced` and no content. A query with objects also returns neighbor evidence one hop away in the graph, marked with the reason `relation`: for an edge that starts at a requested object, the evidence of the object it points to; for an edge that ends at one, the evidence that cites the edge. Code evidence is found only at the generation's revision. For an edge that starts at a requested object, the edge's own evidence must also pass the sharing rules for the recipients, and is checked again just before sharing; so a query without recipients never follows outgoing edges, and says nothing about it. Neighbors count against `limit` and are capped at 50; a cut by the cap is the gap `relations_truncated`. The graph is what was known at the generation's cutoff, so for a time before the cutoff, or a code object at another revision than the generation's, there are no neighbors and the gap is `relations_unavailable`. A snapshot fenced while a query runs returns no content (`snapshot_fenced`); a query that named no snapshot keeps what it found itself and gets `relations_unavailable` only when it had objects. A build that fails for good leaves its snapshot `building`; the owner clears it by fencing it.

### Code graph builder

`crates/kb-graph` is the first step of the graph builder (#7): a pure library that turns an in-memory source tree at a pinned revision into relation claims. It does no I/O (no git, network, database or process), and it parses with tree-sitter. Rust is the only language so far.

- **Claims.** `defines` (file to symbol), `imports` (from `use`) and `calls`, as `RelationClaim`s per file, sorted so the same tree always gives the same JSON. `defines` is always resolved, and an `imports` claim may resolve to a module, type or function. A `calls` claim is `resolved` (confidence 1.0) only when exactly one free function or inherent method matches, never a trait method: a `use` alias, a definition in the same module, `Self::f` or `self.m()` inside an impl of one local type (when no trait in the tree has a method of that name), or a full crate path, and no local variable, parameter, nested function, generic, macro argument, glob import or block-scoped `use` of the same name is in the way. Modules are followed only when the parent lists them with a plain `mod x;` (not `#[path]`, not declared twice). Everything else is `unknown` (confidence 0.0) with a target of `external:<path>` (the path starts outside the crate) or `name:<text>`. Nothing is guessed. Limits: a `self.m()` call is always unknown (the receiver type and out-of-tree traits decide it); anything defined inside a function body, and every call and `use` inside a module written in a function, is never followed; a definition under `#[cfg]` or `#[cfg_attr]` is never a call target; and a macro invocation outside functions makes calls to same-module items in its scope unknown, because the macro may define items; a macro used as a statement inside a function makes every call path in that function unknown for the same reason. A `use` under `#[cfg]` makes its name ambiguous.
- **Bounds.** A file that has a syntax error, nests too deep, times out or panics gives no claims and is reported by path and reason only. Files over the content limit are skipped. A file with more claims than one item may carry is reported as an overflow gap, not truncated.
- **Cache.** Parsing is cached by content (SHA-256, language, grammar version, builder version, depth limit), so a moved file is reused. Linking reruns over the whole tree, so a build with a warm cache equals one with an empty cache.
- **CLI.** `crates/kb-graph-cli` builds the `kb-graph` binary, the separate process that parses untrusted source (never inside kb-api or kb-worker). `kb-graph <repo> --commit <full sha> --out <dir> --binding … --provider … --instance … --locator-base <plain https URL> --acl-version …` reads that commit with plumbing only (`rev-parse`, `config`, `cat-file`, `ls-tree`; never `show`, `log` or anything that reads a work tree), through argument arrays with no shell. It runs the `git` it finds once in the absolute entries of `PATH` (an empty or relative entry such as `.` is ignored, so a `git` planted in the repository never runs), and every git call has a time limit (`--git-timeout-secs`, default 60) and an output limit; a call over either is killed. It never checks out, builds or runs repository code, but it does run `git`, so it depends on these defences, which together need Git 2.31 or later (`rev-parse --path-format`): the caller's `GIT_*` variables are dropped; system and global config are empty; `GIT_NO_REPLACE_OBJECTS=1`, `core.commitGraph=false`, `core.fsmonitor=false`, `log.showSignature=false`; every transport is disallowed (`GIT_ALLOW_PROTOCOL` empty and `protocol.<name>.allow=never`); `GIT_NO_LAZY_FETCH=1` (honoured from Git 2.45.0 and the maintenance releases 2.39.4, 2.40.2, 2.41.1, 2.42.2, 2.43.4 and 2.44.1, so an older Git relies on the disallowed transports and the next refusal). It refuses a repository with `info/grafts`, `objects/info/alternates`, `extensions.partialClone` or a `remote.<name>.promisor` setting (read with its config includes), a `.promisor` pack, or a symlink anywhere under `objects` or `refs` or as `config`, `HEAD` or `packed-refs` (a symlinked object store would leak another repository's files into a batch), and one whose git directory or common directory is outside the repository path you give (so a `.git` file or a linked work tree pointing elsewhere is refused; pass the main repository). It refuses a tree with an empty, `.`, `..` or `.git` (any case) path segment, or a path listed twice. The recursive listing is read as a stream and git is killed past `--max-tree-entries` (default 1,000,000) entries, because shared subtrees let a tiny tree list billions; sizes come from `cat-file --batch-check`, not from the listing. A commit object over 1 MiB, or a committer time outside the years 1 to 9999, is refused. Only regular Rust blobs are read: symlinks, submodules, Rust files over the content limit or not UTF-8, and other languages are skipped and listed in the JSON summary on stdout (paths only). `--max-total-bytes` (default 512 MiB) caps the Rust source held in memory and the run fails above it before reading any blob, while the entry cap bounds the listing, not the source. It writes one item per Rust file (`file` object, path as `native_id`, the commit as `revision`, `sha256:` digest, the file's claims) as `batch-0001.json`, `batch-0002.json`, … of `ingest-request/v1`, at most 100 items and 8 MiB each. A file that parsed with no claims is sent with an empty set. A file that gave no claims because of a parse error or a claim overflow is not sent and is listed under `withheld` and `gaps`: the service reads an omitted `relations` as an empty set and would erase the links an earlier build recorded. Files are written to a private temporary directory (0700, files 0600) next to `--out` and renamed onto it only when all are written. It does not post: a connector sends the files to `/v1/ingest`. The parse cache is in memory only.
- **Not yet.** Other languages, re-exports, calls inside macros, trait dispatch, method calls on values other than `self`, tests, APIs and events, posting the batches to `/v1/ingest`, an on-disk parse cache, diff-driven updates, and temporary PR indexes. The contract is unchanged: claims carry no detection method yet; that is deferred to #89.

## 繁體中文

假設訂單事件把 `orderId` 改成 `order_id`，哪些程式還在讀舊欄位？平台會依指定版本找出相關程式碼和當初的設計決策，附上讀者有權查看的出處。如果接收端已經支援兩種欄位名稱，審查時就能排除這個疑慮。

### 運作方式

1. **選擇資料來源。** 由負責人逐一核准 repo 和可讀取的資料。第一版先從 GitHub 的程式碼、PR、Issue 和架構決策紀錄開始。
2. **同步異動。** 每個來源各自記錄進度，定期比對漏掉的異動。無法補回的資料要標示缺口，撤權後一併停用相關摘要與索引。
3. **整理知識。** 保留來源版本，區分討論中的建議和已確認的決策。各 repo 預設隔離，跨 repo 分享特定版本的契約需另行核准。
4. **提供查詢。** 檢索前和分享前都要確認權限。回覆附上出處、更新時間與查證限制。未來可透過同一個 API 支援程式開發助手、新人導覽和內部搜尋。

圖中的三個 KB 代表邏輯上隔離的資料範圍。從匯入到輸出，每個步驟都要檢查權限。這個 repo 用來維護平台設計、程式、契約和合成測試資料。客戶資料、憑證與執行時的索引只留在核准的環境。

第一個里程碑是以同一份 GitHub 變更，比較純本機審查與使用 KB 的結果。審查工具仍可離線使用。後續才會接入 Jira、Azure DevOps、Confluence，以及經核准的 Slack 討論串和 LINE 訊息。

已經拍板的決策寫在 ADR 裡：[獨立服務](design-docs/adr/0001-standalone-kb-service.md#繁體中文)、[有版本的契約](design-docs/adr/0002-versioned-contract.md#繁體中文)、[權限檢查與撤權](design-docs/adr/0003-permission-and-revocation.md#繁體中文)。誰能讀寫哪些資料，見[資料流](design-docs/data-flow.md#繁體中文)；部署、migration、回退和備份，見[維運](design-docs/operations.md#繁體中文)。

### 快照

維運人員可以要求重建（`POST /v1/rebuild`，帶上 repo 和程式碼版本）。服務會替該 repo 的關聯圖編下一個世代，由背景 worker 依當時已存的宣告建出來，之後查詢就能對同一個世代重跑。讀取端用 `snapshot` 或 `revision` 指定世代：指定後的查詢不會讀到世代截止時間之後的資料，仍然套用當下的權限，被撤權的項目會立刻從結果消失。世代還在建置中、不存在，或對應的是別的版本時，回覆會帶缺口；已封存或已清除的世代回 `snapshot_fenced`，不含任何內容。查詢指定物件時，也會附上關聯圖中相隔一步的出處，理由標為 `relation`：關聯從查詢的物件出發時，附上它所指向物件的出處；關聯指向查詢的物件時，附上引用這條關聯的出處。程式碼出處只找世代建置時那個版本的。關聯從查詢的物件出發時，這條關聯自己的出處也要通過對收件對象的分享規則，並在分享前再檢查一次；所以沒有收件對象的查詢不會沿著出發的關聯走，也不回任何缺口。這些出處也算在 `limit` 內，最多 50 筆，被上限截掉時回缺口 `relations_truncated`。關聯圖反映世代截止時間當下已知的內容，所以查詢的時間早於截止時間，或程式碼物件的版本與世代的版本不同時，不附任何相鄰出處，並回缺口 `relations_unavailable`。查詢進行中快照被封存，就不回任何內容（`snapshot_fenced`）；沒有指定快照的查詢則保留自己找到的內容，只有查詢帶物件時才回 `relations_unavailable`。建置永久失敗的快照會停在 `building`，由擁有者將它封存來清掉。

### 程式碼關聯圖建置

`crates/kb-graph` 是關聯圖建置器（#7）的第一步：純函式庫，把記憶體中、固定版本的原始碼目錄轉成關聯宣告。它不做任何 I/O（沒有 git、網路、資料庫或子行程），用 tree-sitter 解析。目前只支援 Rust。

- **宣告。** `defines`（檔案到符號）、`imports`（來自 `use`）和 `calls`，每個檔案輸出一組排序過的 `RelationClaim`，同一份目錄一定產生相同的 JSON。`defines` 一定是 `resolved`，`imports` 可以指向模組、型別或函式。`calls` 只有剛好一個獨立函式或固有方法（inherent method）符合時才標 `resolved`（信心值 1.0），trait 的方法一律不算：`use` 別名、同一模組內的定義、只對應一個本地型別的 impl 裡的 `Self::f` 或 `self.m()`（前提是目錄內沒有任何 trait 有同名方法），或完整的 crate 路徑；而且同名的區域變數、參數、巢狀函式、泛型、巨集參數、glob import、區塊內的 `use` 都不能擋在中間。模組只有在上層用單純的 `mod x;` 列出時才會跟進（`#[path]` 或重複定義都不跟）。其餘一律標 `unknown`（信心值 0.0），目標是 `external:<路徑>`（路徑從 crate 外開始）或 `name:<名稱>`，不做猜測。限制：`self.m()` 一律是 `unknown`（要看接收者型別和目錄外的 trait）；函式內定義的東西、函式內寫的模組裡每個呼叫和 `use` 都不跟；掛了 `#[cfg]` 或 `#[cfg_attr]` 的定義不會成為呼叫的目標；函式外的巨集呼叫會讓同一範圍內對同模組項目的呼叫變成 `unknown`，因為巨集可能定義新項目；函式內以陳述式呼叫的巨集，同樣會讓該函式內所有呼叫路徑變成 `unknown`。掛了 `#[cfg]` 的 `use` 會讓它的名稱變成無法確定。
- **限制。** 檔案有語法錯誤、巢狀太深、逾時或 panic 時，不產生宣告，報告只記路徑和原因，不記內容。超過內容上限的檔案直接略過。宣告數超過單一項目上限的檔案會報成缺口，不會截斷。
- **快取。** 解析結果依內容快取（SHA-256、語言、文法版本、建置器版本、深度上限），所以搬移過的檔案可以直接重用。連結步驟每次都對整份目錄重跑，因此不論有沒有快取，結果都一樣。
- **命令列工具。** `crates/kb-graph-cli` 產生 `kb-graph` 執行檔，這是獨立的行程，專門解析不可信的原始碼（不會跑在 kb-api 或 kb-worker 裡）。`kb-graph <repo> --commit <完整 SHA> --out <目錄> --binding … --provider … --instance … --locator-base <單純的 https URL> --acl-version …` 只用底層指令（plumbing）讀取該 commit（`rev-parse`、`config`、`cat-file`、`ls-tree`，不用 `show`、`log`，也不碰工作目錄），透過參數陣列呼叫，不經 shell。它執行的 `git` 只在 `PATH` 的絕對路徑項目裡找一次（空項目或 `.` 這類相對項目一律忽略，所以放在 repo 裡的假 `git` 不會被執行），每次呼叫 git 都有時間上限（`--git-timeout-secs`，預設 60 秒）和輸出上限，超過就中止該行程。它不會 checkout、建置或執行 repo 裡的程式，但它會執行 `git`，所以要靠下列防護，合計需要 Git 2.31 以上（`rev-parse --path-format`）：丟掉呼叫端的 `GIT_*` 變數；系統與全域設定留空；`GIT_NO_REPLACE_OBJECTS=1`、`core.commitGraph=false`、`core.fsmonitor=false`、`log.showSignature=false`；所有傳輸協定一律禁用（`GIT_ALLOW_PROTOCOL` 設為空、`protocol.<名稱>.allow=never`）；`GIT_NO_LAZY_FETCH=1`（Git 2.45.0 起，以及維護版 2.39.4、2.40.2、2.41.1、2.42.2、2.43.4、2.44.1 才會遵守，更舊的版本靠禁用傳輸協定和下一條的拒絕來擋）。repo 有 `info/grafts`、`objects/info/alternates`、`extensions.partialClone`、`remote.<名稱>.promisor` 設定（連同 config 的 include 一起讀）、`.promisor` pack，或 `objects`、`refs` 底下任何符號連結、或 `config`、`HEAD`、`packed-refs` 本身是符號連結（符號連結的物件庫會把別的 repo 的檔案洩漏進批次）就拒絕；git 目錄或 common 目錄不在你指定的 repo 路徑底下也拒絕（所以指向別處的 `.git` 檔，或連結的 work tree 都會被拒絕，請改傳主 repo）。tree 裡有空的、`.`、`..` 或 `.git`（不分大小寫）路徑片段，或同一路徑出現兩次，也拒絕。遞迴列出的內容以串流讀取，超過 `--max-tree-entries`（預設 1,000,000）筆就中止 git，因為共用子目錄的 tree 用很少的物件就能列出數十億筆；檔案大小來自 `cat-file --batch-check`，不來自列表。commit 物件超過 1 MiB，或 committer 時間不在西元 1 到 9999 年之間，也拒絕。只讀一般的 Rust blob：符號連結、submodule、超過內容上限或不是 UTF-8 的 Rust 檔、其他語言的檔案都會略過，並列在 stdout 的 JSON 摘要裡（只有路徑）。`--max-total-bytes`（預設 512 MiB）限制放進記憶體的 Rust 原始碼總量，超過就在讀任何 blob 之前失敗；筆數上限限制的是列表，不是原始碼。每個 Rust 檔輸出一個項目（`file` 物件、路徑當 `native_id`、commit 當 `revision`、`sha256:` 摘要、該檔的宣告），寫成 `ingest-request/v1` 的 `batch-0001.json`、`batch-0002.json`……，每批最多 100 個項目、8 MiB。解析成功但沒有宣告的檔案，送出空集合。因為語法錯誤或宣告過多而沒有宣告的檔案不會送出，列在摘要的 `withheld` 和 `gaps`：服務會把省略的 `relations` 當成空集合，會抹掉先前建置記下的關聯。檔案先寫進 `--out` 旁邊的私有暫存目錄（目錄 0700、檔案 0600），全部寫完才改名成 `--out`。它不負責送出：由 connector 把檔案送到 `/v1/ingest`。解析快取只在記憶體裡。
- **尚未做。** 其他語言、re-export、巨集裡的呼叫、trait 分派、`self` 以外的方法呼叫、測試、API 與事件、把批次送到 `/v1/ingest`、磁碟上的解析快取、依 diff 更新，以及暫時性的 PR 索引。契約沒有改：宣告目前沒有偵測方法欄位，留到 #89。
