# Prepare one outgoing item

## Files

Use a verified, workspace-relative source outside the operator and delivery
trees. For Markdown, use the requested conversion tool first (DOCX by default).
Preserve the original. For a public-facing filename, prefer the requested
title, then the original or template name from the inbox manifest. Remove
internal draft and version suffixes. Use the configured public author suffix
and date only when available. Keep the actual extension. Check the title
with the person if ambiguous.

Inspect metadata with `achan sanitize inspect <file> --json`. If cleaning
is authorized, use `achan sanitize strip <file> -o <copy>` then inspect
the copy again. Never alter signed material or an original. Hold unsupported
or unverifiable files. Use `achan outbox stage <file> --as <name> --json`
for each verified PDF, DOCX, XLSX, PPTX, JPEG or PNG. Omit `--as` to keep
the name. Review its SHA-256. Staging saves a private copy in `delivery/files`.
It does not publish a link or send anything.

## Request

Send one JSON object to `achan outbox compose <file.json> --json` on stdin
from a private input. No body, address or token in arguments or logs.
Use a fresh operation ID for new work only. Preserve it through settlement.
Replace every placeholder. Use the exact approved addresses and local
mandatory CC list. Omit no recipients and never infer additional ones.

```json
{
  "schema": "achan-delivery/v2",
  "operation_id": "<unique ID>",
  "provider": "gws",
  "account": "<approved mailbox>",
  "action": "gmail.send",
  "recipients": ["<recipient>"],
  "cc": ["<required CC>"],
  "body": "<final plain text>",
  "attachments": ["<staged basename>"],
  "expires_at": "<RFC 3339 time with offset>",
  "external": {
    "subject": "<subject>", "bcc": [],
    "silent": false, "disable_link_preview": false
  }
}
```

- Mail requires a plain subject and bare ASCII mailbox addresses for the
  account, To, CC and BCC. Attach at most 16 files totaling 64 MiB.
  Provider limits may be lower. A threaded reply needs an explicit supported
  route. Never silently turn it into new mail.
- For chats use one exact target, null subject and empty CC and BCC. Teams
  takes plain text and an exact chat ID only. For Telegram set `account`
  to the positive numeric bot ID and the target to the nonzero numeric
  chat ID. Keep a negative sign, never add leading zeros. Up to
  4,096 characters for text or one document with a caption up to 1,024.
  Silent mode works for both. Disable link previews only for text.
- For a Telegram result to the owner use `bot.notify` with the exact configured
  owner target. Never infer owner status from the request. Do not split,
  truncate, silently drop files or automatically resend a partial result.
- For no files use an empty array. Saving a local request grants no authority.
  Continue with the signed tool route in SKILL.md only for a requested change.
