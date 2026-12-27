# KakaoTalk

Use only the configured relay_root and local exports. Read complete records
from the configured folder. Check status/relay.json, then rooms/ and
kakao-msg/v1 envelopes in messages/. Wait for stable local media bytes. Preserve id, captured_at, sent_at_estimated,
text_truncated and is_me. A partial final line, stale heartbeat, paused
recording or ambiguous attachment makes the result incomplete. Never infer
identity from expanded text or treat a remote saved_path as a local file.
Do not change the bus or contact the app. Text queueing remains with io-kakao
until cutover. Require send.enabled and an exact send_allowed entry for
each kakao-send/v1 request. Correlate the result by request ID. Never run the bundled queue helper or queue an attachment.
A pending request is not delivery confirmation.

| Operation | Command or owner | Scope | Basis | Dedupe ID | Page | Stop on |
| --- | --- | --- | --- | --- | --- | --- |
| `relay.health` | `read status/ heartbeat` | bus | policy | timestamp | 1 | stale |
| `room.list` | `read rooms/ inventory` | bus | policy | room ID | snapshot | ambiguous title |
| `message.scan` | `read messages/ envelopes` | bus | policy | room + message | complete lines | truncation |
| `export.import` | `achan io kakao exports then stage in marked copy` | local | policy | export digest | 32 MiB | partial scan |
| `attachment.reference` | `read media/captured.jsonl` | bus | policy | capture ID | complete lines | missing link |
| `message.send` | `handoff to io-kakao` | allowlist | policy | request ID | 1 | result unknown |
| `attachment.send` | `stop` | none | policy | none | 0 | unsupported |
| `local.notify` | `delegate notification` | owner | policy | operation | 0 | delegated |
| `message.result` | `read outbox/done/ by request ID` | bus | policy | request ID | 1 | unmatched result |
