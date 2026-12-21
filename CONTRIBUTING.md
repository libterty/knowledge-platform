# Contributing

[English](#english) · [繁體中文](#繁體中文)

## English

Thanks for helping with Knowledge Platform. The repository holds the platform design for now. Code, contracts and synthetic fixtures come next; see the [README](README.md) for what is planned.

### Test data is synthetic only

Customer content, credentials and runtime indexes never enter this repository: not in code, tests, fixtures, docs, issues, pull requests or commit messages. Use made-up repositories, people and tickets. This is the rule contributors are most likely to break by accident, so check your diff for it before every push.

If something real was committed, do not just delete it in a new commit, because it stays in history. Tell a maintainer privately (see [SECURITY.md](SECURITY.md)) and rotate any credential first.

### Run the checks

There is no code yet, so there is no local check command. A `make check` target is being added with the Makefile and CI work; language-specific lint and tests follow with the first code. This section will list the exact command once it exists.

### Branches and commits

- Start a branch from `main` and open the pull request against `main`. Pull requests are squash merged.
- One pull request does one thing.
- Commit messages and pull request titles use Conventional Commits, in English and the imperative mood, with no trailing period: `<type>(<scope>): <subject>`.

| type | When |
|---|---|
| `feat` | New capability or observable behavior |
| `fix` | Bug fix |
| `design` | Design of a component, data model or contract, before code |
| `security` | Isolation, access control, revocation and other security boundaries |
| `ops` | Deployment, operations and runbooks |
| `test` | Tests and synthetic fixtures only |
| `docs` | Docs only |
| `ci` | CI workflows |
| `chore` | Tooling, dependencies and other upkeep |
| `refactor` | Code change with the same behavior |

### Docs

Each document is a single bilingual file with `#english` and `#繁體中文` anchors, like the README. Do not add a separate `*.zh-TW.md` file.

English is the canonical text. Change the Traditional Chinese section in the same pull request. Write it in Taiwan usage, directly in Chinese rather than translated sentence by sentence, and without Simplified characters or mainland terms.

### Issues and pull requests

- Open an issue before starting anything larger than a small fix, so the approach is agreed first.
- In the pull request, say what changed, which issue it closes and how you verified it. List only the commands you actually ran.

### Security

Do not report a vulnerability in an issue, pull request, discussion or commit message. Follow [SECURITY.md](SECURITY.md).

### Code of conduct

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## 繁體中文

感謝你參與 Knowledge Platform。這個 repo 目前放的是平台設計，接下來才會加入程式、契約和合成測試資料，規劃內容見 [README](README.md)。

### 測試資料只用合成資料

客戶資料、憑證和執行時的索引一律不放進這個 repo，程式、測試、測試資料、文件、issue、PR 和 commit message 都一樣。repo、人名和工單請自己編。這是貢獻者最容易不小心違反的一條，每次 push 前都要檢查一次 diff。

如果真的 commit 了真實資料，不要只用下一個 commit 刪掉，歷史紀錄裡還查得到。請私下通知維護者（見 [SECURITY.md](SECURITY.md)），有憑證的話先撤換。

### 執行檢查

目前還沒有程式，所以也還沒有本機檢查指令。`make check` 會跟著 Makefile 和 CI 一起加入，各語言的 lint 和測試等第一批程式落地再補。指令確定後，這一段會寫上實際要跑的指令。

### 分支與 commit

- 從 `main` 開分支，PR 發回 `main`，用 squash merge 合併。
- 一個 PR 只做一件事。
- commit message 和 PR 標題用 Conventional Commits，英文祈使句，結尾不加句點：`<type>(<scope>): <subject>`。

| type | 用在 |
|---|---|
| `feat` | 新功能或使用者看得到的行為改變 |
| `fix` | 修 bug |
| `design` | 元件、資料模型或契約的設計，還沒寫程式 |
| `security` | 隔離、存取控制、撤權等安全邊界 |
| `ops` | 部署、維運和操作手冊 |
| `test` | 只動測試和合成測試資料 |
| `docs` | 只動文件 |
| `ci` | CI workflow |
| `chore` | 工具、相依套件和其他雜項維護 |
| `refactor` | 改程式但行為不變 |

### 文件

每份文件都是單檔雙語，跟 README 一樣用 `#english` 和 `#繁體中文` 錨點分段，不要另外開 `*.zh-TW.md`。

英文是正本，中文段落在同一個 PR 一起改。中文用台灣的用字和說法，直接用中文寫，不要逐句翻譯，也不要出現簡體字或中國大陸用語。

### Issue 與 PR

- 小修正以外的改動，先開 issue 談好做法再動手。
- PR 裡寫清楚改了什麼、關掉哪張 issue、怎麼驗證。只列實際跑過的指令。

### 安全問題

不要用 issue、PR、Discussion 或 commit message 回報安全問題，請依照 [SECURITY.md](SECURITY.md) 處理。

### 行為準則

所有參與者都要遵守[行為準則](CODE_OF_CONDUCT.md)。
