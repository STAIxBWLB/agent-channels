# Telegram

Select the authorized session or bot from the provider settings. Check the
configured runtime before use. Use the session launcher in achan-fetch.
The default limit is 50 text messages total, up to 20 per chat. Omitting chat
can include 20 dialogs. It skips those closed to the account and counts them in
`skippedDialogs`. Always report partial coverage. Never advance a cursor
from this scan. Use the configured adapter only if explicitly available for
the named operation. `--chat` takes the `@username` or `peerId` of an
approved chat, never a title. A scan without it needs its own
approval. An interactive login belongs to the person.

| Operation | Command or owner | Scope | Basis | Dedupe ID | Page | Stop on |
| --- | --- | --- | --- | --- | --- | --- |
| `message.scan` | `telegram_monitor.py` | session | policy | `peerId` + message | 50 | text only |
| `session.read` | `telegram_monitor.py` | session | policy | `peerId` + message | 50 | expired session |
| `export.import` | `achan drop import` | local | policy | export row | 1 | partial export |
| `attachment.download` | `configured download adapter` | session | policy | chat + message + part | 1 | no adapter |
| `bot.notify` | `achan send --external` | bot | policy | operation | 1 | rate limited |
| `message.send` | `achan send --external` | bot | policy | operation | 1 | unknown result |
