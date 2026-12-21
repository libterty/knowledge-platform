# Conversations · 對話與決策

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Slack

**討論串** · [#15](https://github.com/libterty/knowledge-platform/issues/15) · P3

Accept a selected permalink from an approved workspace and channel. Exclude direct messages, external channels and attachments by default. Fetch the parent and [thread replies](https://docs.slack.dev/reference/methods/conversations.replies/) within retention and quota limits. Track workspace, channel, thread and message timestamps. Deduplicate by event ID. Recheck membership on reads and invalidate dependent claims after edits or deletions.

從核准的工作區與頻道接收指定連結。預設排除私訊、外部共用頻道和附件。依保存期限與額度讀取主訊息及回覆，記錄工作區、頻道、討論串與訊息時間戳記。用事件 ID 去重。讀取時重驗成員資格，編輯或刪除後停用相關結論。

A proposal for A followed by a decision for B must preserve the objection and effective date. If replies are missing, mark the discussion incomplete. Only an owner can confirm the decision. If source visibility cannot be verified, withhold the original text.

若一開始提議 A，最後採用 B，要保留異議與生效日期。回覆不齊全就標示缺口，由負責人確認後才列為決議。無法確認原始訊息權限時不提供原文。

## LINE

**指定訊息** · [#16](https://github.com/libterty/knowledge-platform/issues/16) · P3

An approved group explicitly submits a decision to an official account. Verify the [webhook](https://developers.line.biz/en/docs/messaging-api/receiving-messages/) signature and binding before accepting a marked message. Discard unselected content before durable storage or logging. Deduplicate by webhookEventId and retain a minimal message ID for withdrawal handling. Do not assume historical text can be fetched later.

經告知並同意保存的群組，透過官方帳號明確提交決策。先驗證簽章及群組綁定，只接收指定標記的訊息。未選取的內容不寫入儲存或日誌。以 webhookEventId 去重，使用訊息 ID 處理收回事件。不得假設日後可以補抓舊訊息。

If an unsend arrives first, block any later delivery of that message. If it arrives later, suspend the derived decision and purge by lineage. Freeze a binding when the account leaves. For missing history, accept only separately authorized, de-identified decision summaries with owner, source and coverage dates.

先收到收回事件就阻擋後續重送。若決策已入庫，立即停用並沿來源關係清除。官方帳號離群即凍結綁定。舊紀錄只接受另行核准且去識別的決策摘要，附上負責人、出處與涵蓋日期。
