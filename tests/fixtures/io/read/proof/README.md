# Recorded chat and read proofs

All inputs are synthetic. Both captures used isolated CPython 3.9.6
(`python3 -I -B`) with the window from `2026-01-03T12:00:00+09:00` through
`2026-01-10T12:00:00+09:00`. Repeating the transformations produced identical
JSON. No provider, login, command runner or Rust collector participated.

## Chat references

Use `ast.parse` to extract only the function definitions listed below from
the pinned sources. Compile them with postponed annotations, KST at UTC+9
and `datetime.now` frozen at the window end. Use the synthetic rows in
`../chat/` and preserve their order.

- For Telegram, reconstruct message, sender and chat objects from the
  helper fields. Split the composite ID into integers, parse the UTC date
  and use the media type as the mock class name. Call `message_to_dict`
  and `envelope` with no self ID. Preserve `telegram-msg/v1`. The recorded
  helper adds media type and filename, reply ID and forward/edit flags.
  Copy the filename to the attachment and expand the reply ID to
  `chat:message` in `reply_to`. The flags grant no authority. Set
  `SCHEMA` to `chat-index/v1` and call `build_index` with
  `normalize_envelope`, the enriched messages and source metadata by slug.
- For Teams, call `normalize` with the source roster and empty self name,
  using `sender_name`, `html_to_text` and `dedupe_attachments`. The
  `teams-msg/v1` wrapper is new. Keep the returned message fields in the
  legacy `teams-index/v1`. Assemble one surface with `sanitize` for file
  stems, `overlay` for tags and the maximum native ID for the dedupe key.
  Set the selected surface's total and active counts to one and other
  counts to zero. The channel recording includes its root before its reply.

| Source | SHA-256 |
| --- | --- |
| telegram_monitor.py | `3e2a98e6ba0f895d1f2ac39a44246ed34f1f8ca070fc33005d585d38fc5b04ac` |
| telegram_fetch.py | `3a37faeb3aaed267ab26b79b733831d48ac5224b0122e106ff6e6e3f2e0b3ee8` |
| _chatindex.py | `98db8659410d31aba05c5320667062bbeb1c5ab079288b4743de1e85570daff6` |
| teams_fetch.py | `36603d06fe628cf01d2a50833d80decf1412d682852ef56adf060d07e3fc8819` |

| Chat reference | SHA-256 |
| --- | --- |
| telegram.json | `3d4fcb314330a1008b662dcef110aab72e2ab24a2fb9adf600f027b4ae52a276` |
| teams_chat.json | `c797f17e45cb6a093eb3ad7b371297c9191ce25cd49d37be943d279fc054148b` |
| teams_channel.json | `d56888a2107ed9b10e0d35e66979be1b9350520826db8fdc3c50c908c8600679` |

## Independent proofs

Use the three chat cases and the unique `drive.download` case from
`../records/cases.json`. Hash compact UTF-8 JSON arrays with
`json.dumps(parts, ensure_ascii=False, separators=(',', ':'))` and
`hashlib.sha256`. Use lowercase hex without a prefix.

1. Hash `["achan-read/v1", provider, account, operation, team, resource, channel]`
   from the source for `scope`. A missing team becomes JSON null.
2. In envelope order, hash `[scope, envelope.message.id]` for each handle.
   For `files`, hash the raw top-level byte array or record null when
   absent. The 13 bytes of `fixture bytes` without a newline hash to
   `06ef5892a96037b4eaac8d9b3dd5ee8765933a1f199b36cea53d2a163e091ae0`.
3. Construct a fresh `sync-cursor/v1` with the channel, provider, computed
   scope, frozen window and end time as `last_run_at`. Set `source_kind`
   to `messages`, `teams` or `drive.download` respectively. Both
   `items_new` and `messages_seen` equal the first-pass envelope count.
4. Write `scope`, `handles`, `cursor`, `files` in that order with two-space
   indentation and a final LF. The cursor and hashes are independent
   expectations for this read contract.

| Proof file | SHA-256 |
| --- | --- |
| telegram.json | `e6f8724813ec6ae71088b771a72b5b46c8c8c0f2a0833f75bb71b646d7e1e916` |
| teams_chat.json | `f461c7a2982102b97ecbe69e49ef865c7e1705c78d5bb21ca298f2c01dd753b5` |
| teams_channel.json | `5139e554de759ea7e05632e5ccc9130e92952bfbf9f90274a5e7d4d4271bfd0a` |
| drive.json | `91645779f9c6955e9ab8476d46f21860034e4b9be31edb2e8e677bf809f68222` |
