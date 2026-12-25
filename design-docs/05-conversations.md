# Conversations

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Slack

[#15](https://github.com/libterty/knowledge-platform/issues/15) · Phase 5

Accept a selected permalink from an approved workspace and channel. Exclude direct messages, external channels and attachments by default. Fetch the parent and [thread replies](https://docs.slack.dev/reference/methods/conversations.replies/) within retention and quota limits. Track workspace, channel, thread and message timestamps. Deduplicate by event ID. Recheck membership on reads and invalidate dependent claims after edits or deletions.

A proposal for A followed by a decision for B must preserve the objection and effective date. If replies are missing, mark the discussion incomplete. Only an owner can confirm the decision. If source visibility cannot be verified, withhold the original text.

## LINE

[#16](https://github.com/libterty/knowledge-platform/issues/16) · Phase 5

An approved group, told that its submitted decisions are stored and having agreed to it, explicitly submits a decision to an official account. Verify the [webhook](https://developers.line.biz/en/docs/messaging-api/receiving-messages/) signature and binding before accepting a marked message. Discard unselected content before durable storage or logging. Deduplicate by webhookEventId and retain a minimal message ID for withdrawal handling. Do not assume historical text can be fetched later.

If an unsend arrives first, block any later delivery of that message. If it arrives later, suspend the derived decision and purge by lineage. Freeze a binding when the account leaves. For missing history, accept only separately authorized, de-identified decision summaries with owner, source and coverage dates.

