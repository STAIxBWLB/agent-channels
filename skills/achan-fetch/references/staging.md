# Stage local inputs

1. Read `inbox.paths`, `inbox.naming` and `inbox.channels` once. Use the
   configured root channel. Stop on a missing configuration key. A provider subfolder
   identifies `metadata.source_kind`. Its `source_kinds` mapping determines
   kind, falling back to the channel kind. To check how an item first
   entered the inbox, read the manifest's optional `metadata.origin`.
   Local imports record `drop`. Kakao relay messages and export replays
   record `replay`. The `achan stage` command records `download` for every
   item it stages, including mail, chat messages and file downloads.
   Treat a missing origin as unknown. The intake receipt's `source`
   is `drop` for all three.
2. Run `achan drop scan --channel <channel> --list --json`. Omit the channel
   for all channels. Report nonzero counts and unavailable channels separately.
   If the top-level `truncated` is true, only the first 100 channels were
   scanned. Scan each remaining configured channel with `--channel`.
   Each channel's `count` includes the `blocked` files. Blocked files
   come first in `files`, and each group is sorted by workspace-relative
   `path`. Consider `waiting` files for staging.
   For state `blocked`, ask for a rename before import and scan again.
   A folder name with an unsupported character makes its channel unavailable.
   Ask for that rename too.
   If `files_truncated` is true, only the first 200 files are shown for that
   channel. Both counts still cover all residual files.
   The collector owns message records. Avoid staging linked files on their own.
3. Group one topic, its attachments, format variants and sidecars together.
   Choose one primary, retain original names including Korean, and use the
   source's stable ID when available. For chat, pair chat and message IDs.
   Never substitute a conversation ID for a message. Omit the ID for local
   hash-based intake.
4. Use one command for the group. Pass each value as a separate argument.
   Repeat `--file` for up to 63 supporting files, using attachment, sidecar,
   metadata, preview or transcript as appropriate.

```sh
achan drop import <primary> --channel <channel> [--provider-id <id>] [--file <role>=<path>] --json
```

Only use verified local regular files. Keep the source. Let achan hash,
deduplicate, copy and record one pending item. Never edit an inbox-item/v1
manifest or an inbox-receipt/v1 ledger by hand. A duplicate, conflict or hold
does not authorize a second import under a new identity. Scan again and report
imported, duplicate, held and residual counts. Stop on incomplete evidence.
