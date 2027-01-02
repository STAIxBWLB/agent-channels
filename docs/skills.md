# Channel skill migration

This inventory compares the six catalog skills in `@staix/agent-skills` 0.3.0
with the four bundled skills in [#123](https://github.com/STAIxBWLB/agent-channels/issues/123)
and [#124](https://github.com/STAIxBWLB/agent-channels/issues/124).
It covers the catalog entry points, templates and references. It records
design changes and limits, including work that still belongs to the original
owners. It does not certify a live migration.

| Request | Entry point | Limit |
| --- | --- | --- |
| Find a message or stage its files | [achan-fetch](../skills/achan-fetch/SKILL.md) | Intake ends at pending |
| Summarize, choose a proposed location or mine tasks | [achan-triage](../skills/achan-triage/SKILL.md) | In-item proposals only, task extraction read-only |
| Check an approved plan or remove redundant copies | [achan-file](../skills/achan-file/SKILL.md) | Separate decisions. Files in a marked synthetic workspace or an inbox the owner opened, cleans up only in the marked one |
| Draft, send or change a remote resource | [achan-send](../skills/achan-send/SKILL.md) | Seven tool routes require an operator binding and one signed approval |

The [bundle inventory](../skills/bundle.txt) places shared sources inside
each exported skill. The old skills remain available during the transition.
Suite owns linking. This change does not switch the desktop app, scheduled
jobs or workspace writers. An obsolete name in settings could disable an
entire provider. The provider key selects it, with the old matching
`io-<provider>` value still accepted or the field omitted.

## Provider operations

The operation-level inventory is in the [catalog](../crates/achan-core/src/io/catalog.rs)
and the four provider tables. The existing `route` distinguishes provider,
delegated and unsupported operations. The additional `live_route` selects
the integration. Neither one grants consent. A provider rejection cannot
be bypassed by changing routes.

| Original skill | Kept or moved | Changed or withheld and why |
| --- | --- | --- |
| [io-gws](../skills/shared/gws.md) | Gmail search, threads, reads and attachments, Drive search, metadata and downloads, event search and task lists move to fetch. Draft, send, upload, event create/update and task create/update/complete move to send. | Provider configuration and the configured command stay local. Broad calendar and task synchronization remains delegated so it cannot grant a narrower write. Labels, Drive list/share and contacts stay separately declared extensions. |
| [io-mso](../skills/shared/mso.md) | Fetch covers Outlook searches, messages, settings and events, OneDrive, SharePoint, personal Teams chat and directory reads, OneNote, Planner and To Do. Send covers mail move/draft/send, settings changes, file uploads and shares, chat sends and OneNote creation. | Calendar, Planner and To Do writes remain delegated. Channel bodies, channel posts, administrative scopes and unlisted command-map examples such as file conversion, move or copy cannot become operations via a skill. The old command map also describes search-folder creation and tenant administration outside the catalog. |
| [io-telegram](../skills/shared/telegram.md) | Fetch owns session reads, message scans, exports and attachment intake. Interactive login and scan helpers retain the shared interpreter launcher. Bot notification and explicitly configured message changes belong with send. | The scanner only returns text, at most 20 per chat, 20 dialogs by default and 50 total by default. Results are partial. It supplies no general attachment downloader, bot sender or complete history. |
| [io-kakao](../skills/shared/kakao.md) | Fetch reads status, rooms, message envelopes, exports and attachment references. The relay owns status, rooms, messages, media and completed requests. Consumers own pending requests and their attachments. | Local notification remains delegated. Existing text queueing stays with io-kakao until cutover. The packaged script alone provides no permission. The older attachment option conflicts with the receiver and is unsupported. The original request ID remains the key for checking results. |
| All providers | Exact capabilities, local credentials, account choice, source-native IDs and resource access remain local. The shared [error guide](../skills/shared/errors.md) distinguishes granted scopes, inferred scopes, access denial, expired sessions, rate limits and partial results. | Repeated boot steps merge into discovery and doctor. Positive scope hints cannot prove consent. Even a provider draft needs approval. Final targets, CC, files, text and policy must match the decision. An uncertain attempt is held to prevent duplicates. |

### Kakao queue helper configuration

The bundled [queue helper](../skills/achan-send/scripts/kakao_send.py)
reads only `workspace.config.yaml` under `--work`. If the file uses other
YAML features anywhere, supply the intended folder with `--relay-root` to
skip the file entirely. This setting selects the queue and grants no
permission to send.

```yaml
io:
  providers:
    kakao: # relay settings
      relay_root: "Project #1/relay"
```

Use a single UTF-8 document with space indentation. The helper checks the
whole file, including lines after the folder, before writing anything.

- Blank lines, comment lines and one optional `---` before the first entry
  are allowed. Start a trailing comment with a space and `#`. A hash in
  quotes or in `relay#1` belongs to the value.
- Use `key:` or `key: value`. Keys start with an ASCII letter, digit or
  underscore and can also contain `.`, `/` and `-` after the first character.
  Indent children of an empty entry and align siblings. Lists accept
  `- item`, `- - item` and `- key: value`. A list can also start in the
  same column as its parent key.
- Keep each value on one line. Plain text cannot start with a YAML indicator,
  contain a colon followed by a space or end with a colon. Single and double
  quotes preserve the enclosed text. Escapes, backslashes in quotes and
  doubled quotes are unsupported. Elsewhere in the file, lists and maps
  such as `[one, {key: two}]` must close on the same line. Quote text with
  a `?` or leading `:` inside these collections.
- Write `io`, `providers` and `kakao` as nested block mappings. Each key on
  this path, including `relay_root`, may occur only once under its parent.
  The folder must contain at least one non-whitespace character.
  Quoted names such as `" relay "` keep their spaces. Quote names that
  look like nulls, booleans, numbers or dates, for example `"12"` or
  `"2026-12-31"`.

Block text, anchors, aliases, tags, quoted keys and tabs outside comment
lines are unsupported. The helper also refuses control characters and
invisible format characters such as a byte order mark or a zero-width
joiner, even in comments. The error gives the line number and
`--relay-root` without showing the line.

A missing key, empty string, whitespace-only string or comment-only value gives
`relay_root_not_configured`. A missing file gives the same code and says
that `workspace.config.yaml` was not found under `--work` without printing
the path. An empty or whitespace-only `--relay-root` reports that the
option is empty and skips the file. All these errors exit 1 before the
helper queues a request or copies an attachment.

## Outgoing files and results

The outbound amendment to #123 moves seven message and mail operations
to `live_route=tool`. The provider tables contain no direct alternative
for them. The [outbox](../skills/achan-send/references/outbox.md) also
covers these requests from neighboring workflows.

| Former workflow | In achan | Remaining difference |
| --- | --- | --- |
| Prepare a copy for sharing | Stage a clean file under its outgoing name with a local digest receipt. The skill chooses a title from context. | Export format conversion remains with the document tools. Private delivery storage is separate from the shared monthly archive. No public copy or link is created. |
| Report results to the owner | Mail and Telegram use the same request, file checks and approval as third-party delivery. A notification must target the configured owner. | One effect per approval. No implicit default target, automatic splitting, truncation, receipt import or partial resume. A Telegram document and its caption form one message. |
| Change a provider | Draft and send have distinct grants and independent operation IDs. A Teams chat cannot grant a channel post. | Non-message resource changes keep their existing owners. The reference adapter uses a bot for Telegram and plain text for mail. No native reply threading, personal-session sends or Kakao memo API. The Kakao relay stays separate. |

The existing catalog remains available for work that has not migrated.
Do not switch senders to recover an interrupted operation. There is no
production account, token or destination in this change.

## Intake rules

The [staging guide](../skills/achan-fetch/references/staging.md) replaces
the prose writer in `inbox-intake`. Judgment about related inputs stays in
the skill. The template and schema references describe data now produced by
the importer.

| Former rule | Disposition and reason |
| --- | --- |
| Find settings by walking up, read provider, inbox paths and naming | Changed to an explicit workspace root or current directory so the command cannot select a parent accidentally. Configured root channels, drop aliases and names remain authoritative. Missing configuration stops intake. |
| Group same-topic messages, variants, attachments and metadata | Kept in fetch. One primary and up to 63 supporting files per import bound the open file count. Roles are attachment, sidecar, metadata, preview or transcript. An already linked file stays eligible as an attachment in a new message. |
| Keep channel identity across subfolders | Moved to `drop import`. The first subfolder supplies `metadata.source_kind`. The channel's `source_kinds` mapping or default sets the kind. |
| Identify how an item first entered the inbox | The optional manifest field `metadata.origin` records `drop` for a local import, `replay` for a Kakao relay message or export, and `download` for every item staged with `achan stage`, including mail, chat messages and file downloads. A missing field means unknown. Duplicate checks ignore origin, and recovery preserves the existing manifest. The intake receipt's `source` stays `drop` for all three paths. |
| Preserve original names and bytes, default copy for drops | Moved to import. The primary name, including Korean text, stays in `source.original_name`. Supporting names remain in the raw directory. Moving or deleting sources during staging was dropped to protect originals. |
| Prefer a provider-native identity | Kept. Mail uses the message identity, cloud files their file ID or source URI, chats a paired chat/message ID or export row ID. Hash-based local intake uses the primary SHA-256. A thread alone cannot identify a message. |
| Create another duplicate item and link the prior receipt | Changed to the existing import replay, duplicate or hold result. Evidence in pending and settled records protects against a second effect. A changed companion cannot silently extend a pending group. |
| Construct the item from the template | Moved to import. The inbox-item/v1 record retains ID, pending status, channel, provider, kind, zoned time, dedupe key, source, metadata and relative file entries with role, MIME and SHA-256. Configured item naming replaces manual slug construction. |
| Free-form processing hints and intake mode | Kept as source metadata. Missing or unknown mode means manual. Only an automated producer marks auto. Unknown hints carry no authority. Triage uses context without rewriting historical manifests. |
| Append one intake receipt | Moved to the locked writer. inbox-receipt/v1 JSONL includes run ID, timestamp, event, item ID, channel, provider, kind, status, dedupe key, source and destination. Existing intake, process, route, reject, close, duplicate and correction rows remain readable. Corrections retain supersedes and note. Historical rows stay intact. `doctor --receipts` checks without a manual rewrite. |
| Count residual files | Moved to `drop scan`. Recursion excludes message subfolders, root message records, OS noise, placeholders, configured ignore globs (bare names at any depth, relative paths including `**`) and hashes already represented by item files across states. An unreadable folder or overlapping drop roots leave affected counts unavailable. Invalid active manifests, malformed YAML, mismatched directory IDs or unsafe file paths invalidate the shared index. The read-only scan reports gaps in terminal history separately and can hash retained raw content for legacy entries. Cleanup still requires strict manifests and verified originals. The optional shell counter is no longer needed. |
| Identify files that need a rename | Each channel's `count` includes `blocked` files with unsupported names. Only `drop scan --list` returns `files`, blocked first and then waiting, each group sorted by workspace-relative `path`, with `state` set to `waiting` or `blocked`. Above 200 files per channel, `files_truncated` is true and both counts remain complete. Fetch reports blocked files for renaming before import. A folder with an unsupported name makes its channel unavailable, and the guidance names that cause. Cleanup still refuses unsupported names. |
| Keep provider access, routing, knowledge extraction and tasks separate | Merged provider reads with staging in fetch. A local import never needs a provider. Classification, filing and downstream work stay outside the intake writer. |

## Processing rules

The previous `inbox-process` workflow included proposal, review, application
and cleanup. Splitting those decisions removes the need for a separate set
of permissions in each mode.

| Former rule | Disposition and reason |
| --- | --- |
| Select all pending, root channel or explicit IDs with user context | Kept through `item list` and `item check`. The channel stays a root key. Free text, a user context block and key-value hints guide judgment. Saving them into the manifest was dropped to limit proposal writes. |
| Stage channel drops before processing, report residuals in every mode | Staging moved to fetch. Triage always reads `drop scan`, including unattended and task runs. Before reporting an attachment as missing, it checks `drop scan --list` for the name and reports any match. It never stages, so a review cannot create an intake receipt. |
| Read settings, registry, hooks and schemas once per batch | Kept. Failed items retain a reason, other items continue and counts distinguish omissions. Static schemas are scoped to the requested mode. |
| Validate manifests, extract native text and fall back to read-only conversion | Moved to item checks and the [proposal guide](../skills/achan-triage/references/proposal.md). Unsupported or empty extraction stays pending. Scans use OCR with correction. No document generation or silent empty summary. |
| Summary frontmatter and three Korean sections | Kept in the proposal guide. Description, domain and existing MOC topics require evidence. Ambiguity gets ranked choices. Missing dates remain unknown. |
| Classify as action, schedule, info, ideation or noise | Kept as a proposal only. Shadow classification cannot authorize routing. Transcripts go to meeting review. Ideation proposes the memos collection and individual seeds from configured scratchpad keys, without a dependency on a parent-directory adapter. |
| Rank by registry and resolve weak scores below 3 | Kept. Optional enrichment supplies evidence and related meetings. The kind, tree map, existing numbered directories and standard categories guide the subfolder. Ambiguity means low confidence, an incoming suggestion or a hold. New unit trees remain with their owner. |
| Write a route block, preserve names and propose tracked-text renames | Kept in the proposal format. One Destination section holds scalar values and repeated filed_as mappings. Non-ASCII Markdown, text and SVG names need English slugs. Other names stay as they are unless a mapping gives a new one. Any type can have a mapping, and the extension must stay the same. A mapping can also name one folder of originals. A caveat, null destination, low confidence, noise, handoff or missing required rename blocks filing. |
| Desktop progress and one review object per batch | Kept in the [review contract](../skills/achan-triage/references/review.md). Every selected item has a decision. Residuals belong in progress or the summary. The desktop owns confirmation. |
| Unattended explicit-ID proposals | Kept with the same write limit as interactive review. Only the selected pending items' extraction, summary and route files can change. No receipt, move, automatic apply or follow-up invocation. |
| Read-only extract-tasks | Kept in the [task contract](../skills/achan-triage/references/tasks.md). Pending summaries or extracts, recent meetings and the latest digest inform deduplicated Korean candidates with all origins. Feedback affects style only. The desktop registers drafts. |
| Optional hooks | Residual counting and route validation move to commands, avoiding arbitrary process launches. The digest remains an input. Digest output, task registration, vault writes and connections stay with their owners because they change other stores. |
| Move items into terminal states and append a route receipt | Only approved filing moves to `item apply`. In a real inbox it stays off until the owner turns it on. Other transitions stay with their owners. Failed and ambiguous items remain pending for review. Manual moves and manual receipt edits would create another writer. |
| Automatic cleanup after filing, source-directory and processed-inbox hooks | Replaced by a separate preview and approval. Only non-message drop copies with matching verified done, duplicate or rejected originals qualify. A terminal status must match its queue. Pending and failed items veto a match. External downloads, terminal raw files, records and last copies stay untouched. Each batch of up to 100 uses reversible synthetic trash. An interrupted move reports the recovery location and requires a new preview and approval. |

## Comparison with existing writers

This is a source comparison, with no production writer migration or live
parity claim. The desktop `apply_inbox_decisions_in_transaction` consumes
an acceptance or rejection and an optional destination. It can finish an
item without a destination. Its `file_raw_originals` keeps raw names,
including directory entries, chooses collision-free names and can roll
back its new copies on failure. The workspace script `inbox_route.py`
parses a destination block, normalizes Korean names for repeated rename
mappings and supports separate close, duplicate and rejection dispositions.
It can also choose a suffix when a target exists.

The achan skill requests a specific plan, requires a separate human decision
and refuses an ambiguous destination. When a name is occupied it previews
the first available `-copy`, `-copy-2` or later suffix before the extension.
Only a fresh decision on the new fingerprint can authorize those names.
It never improvises a suffix during apply or removes a published copy. The plan
covers a pending item with an intake receipt, a checked summary and route, and up to
256 manifest-listed originals with matching hashes. An original sits in the
raw directory or in one folder below it. The folder stays one name at the
destination. An occupied folder name gets a proposed `-copy` name like a file,
because a merge would mix two items. Deeper trees, links, special files, empty
folders and unlisted files hold the item. A `.DS_Store` file is ignored. Each proposal document
and the manifest are bounded at 2 MiB. Only action, schedule or info at high
or medium confidence can qualify. A transcript is a handoff. At most one
new leaf directory is allowed. A linked path, a hidden path component, a
protected tree, unknown rename source or more than 8,192 pre-existing
destination entries blocks the plan. The folder of originals follows the same
rule for protected names. A name that the file system cannot hold is refused
in the preview (`unsafe_destination`). So is a state directory whose path leaves
no room for the recovery record, unless the workspace already fails to load with
such a path. With a folder, so is a path that is too long
for a later step (`unsafe_destination`), and two original names that differ only
in Unicode form (`invalid_files`). Short names that Windows adds to long ones and programs that
write without the common lock are not supported.

A retry after the receipt compares the published copies with the approved
plan before it removes the recovery record. A changed, added or missing copy
holds with `unfinished_filing_changed`. Other files at the destination do not.
The preview gives the same answer as the retry.

Unfinished copies of the originals of one item are in one folder of the state
directory, named `.f` and eight hexadecimal digits. A filing that was stopped
hard leaves it there. The next `achan item apply` of that item replaces it, and
removes it before it removes the recovery record. Without a recovery record the
folder is not achan's: the filing stops with `conflict` before any write and
keeps it. Temporary copies of the receipt log and of item records are not in
that folder and can stay after a hard stop.

The route parser accepts a case-insensitive Destination heading prefix
through the next level-two heading. It unwraps one pair of backticks,
keeps the first scalar value and accumulates distinct rename rows using
either `->` or `→`. Korean filename matching uses NFC. A double space or
a parenthesis after a space in a destination marks a caveat. Unknown fields
cannot grant permission.

A rehearsal workspace has a regular `.achan-filing` file containing
`synthetic-v1` followed by a single LF. A marker does not attest approval.
A real inbox files only with `inbox.filing: live`, which is off by default.
The owner turns it on after the other writers call achan, take the shared
lock or have stopped. An item that another tool has claimed is refused. See
[File in a real inbox](../README.md#file-in-a-real-inbox).

## Offline comparison

The baseline used the six catalog skills in version 0.3.0. Independent
single-choice readings used the same ordered [64 prompts](../tests/fixtures/skills/requests.txt)
in English and Korean, including eight out-of-scope requests. Readers
received the descriptions and the option to abstain, without the answer
key. Catalog descriptions scored 62/64. Both errors assigned cleanup to
intake. The first four-skill draft scored 60/64. Its misses covered Google
Tasks, Planner, staged attachment extraction and OneNote. Naming those
tasks in the descriptions brought the repeat to 64/64. Another reader
scored 64/64 after adding explicit outbox and result delivery triggers.
These are
development-set observations after tuning. They do not measure routing on
unseen requests or actual host selection. The [saved trials](../tests/fixtures/skills/selections.tsv)
use suffixes, with `none` for abstention.

The [comparison script](../scripts/compare-skills.py) reads each required
instruction or reference once per task, starting cold. A call here means
one file read. Bytes are UTF-8 including frontmatter. This excludes optional
error branches, workspace settings, provider responses, business data and
program execution. It measures the cost of loading instructions only.

| Fixed task | Catalog bytes | Bundled bytes | Catalog reads | Bundled reads |
| --- | ---: | ---: | ---: | ---: |
| Search Gmail | 1,417 | 6,290 | 1 | 2 |
| Import one Teams chat | 22,351 | 10,383 | 6 | 3 |
| Read recent Telegram messages | 1,766 | 4,497 | 1 | 2 |
| Inspect the Kakao bus | 6,820 | 4,969 | 2 | 2 |
| Send approved Outlook mail | 12,579 | 12,175 | 2 | 3 |
| Prepare desktop review | 26,722 | 7,737 | 5 | 3 |
| Extract task candidates | 22,794 | 3,608 | 3 | 2 |
| File one approved item | 24,678 | 3,504 | 4 | 1 |
| Total | 119,127 | 53,163 | 24 | 18 |

Gmail and Telegram load more text because the new references include
operation-specific access checks, limits and failure guidance. The largest
savings come from separating filing and task extraction from review.
Outlook submission includes the third read for the private request format.

### Desktop format check

An isolated Bun check fed the two reference examples to
`parseInboxReviewArtifact` and `parseTaskCandidatesArtifact` from Maru
at `26af8c23`. Both results matched the embedded JSON exactly. The check
used only the parser sources with throwing stubs for the draft and event
APIs. It did not start a desktop session or a writer. The in-repository
test `exports_keep_the_desktop_review_and_task_candidate_contracts`
checks the examples without a second checkout.

### Packaging checks

The release builder and compiler read the same sorted [allowlist](../skills/bundle.txt).
The listing digest covers each skill-relative path, NUL, its file bytes and
NUL in that order. The native smoke step compares a fresh export to the
verified archive. Python, Bash and Telethon remain external dependencies.
The interpreter launcher is carried over from the catalog without modifying
its bytes. The legacy Kakao queue helper was too. Since then #138 and #140
corrected its description and help, and #155 and #160 changed how it reads
[`relay_root`](#kakao-queue-helper-configuration). The tests run the bundled
copy. The Telegram login
and scan helpers were carried over as well, until #126 changed them. They now
refuse a total limit below 1 before any access and report a failure as an error class, a cause and
a next step, without names, chat IDs, paths or provider text. The output of a
successful scan gains `peerId`, which tells a user, a group and a channel with
the same number apart. Deduplicate by it and the message. `--chat` takes only
a `peerId` or an `@username`, no longer a title, phone number or link. The
login no longer names the account itself.

Agent Suite source at `340fa2e` accepts package-relative skill paths in
`suite-catalog/src/manifest.rs`, extracts regular archive entries in
`release.rs` and resolves release assets under the active version in
`store.rs`. The CLI sync implementation uses manifest skills for link
planning. This is a source compatibility check. Live linking, rollback on
an installed host and retirement of the old catalog entries remain separate.
