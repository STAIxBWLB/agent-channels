# C1 ledger comparison

Use synthetic data only in this repository and CI. Run the offline tests with
`cargo test --locked --offline --workspace -- --test-threads=2` after dependencies
are available.

## Recorded Kakao comparison

Run `cargo test --locked --offline --workspace compare -- --test-threads=2`.
For a manual run with a built CLI, use a private directory you control. Keep
its paths and input files stable during the run.

```sh
copy=$(mktemp -d)
cp -R tests/fixtures/io/compare/. "$copy/"
printf 'achan-compare/v1\n' > "$copy/.achan-compare"
for page in first overlap first
do
  achan --workspace "$copy" compare --page "$page.page.json" --reference "$page.reference.json" --json
done
```

The first run adds three receipts. The overlapping page adds one. Replaying
the first page adds zero and preserves the later cursor. The existing
`.achan-compare` marker doubles as an exclusive lock. Inputs are regular,
relative files inside the copy. Each matching page commits the index,
verified asset bytes keyed by SHA-256, cumulative receipts and
`sync-cursor/v1` in one atomic replacement of `.achan-compare-state.json`.
Receipt keys hash the JSON tuple of provider, scope, room ID and full
native message ID. Changed rows for an existing identity, unknown older
pages and damaged checkpoints fail closed. A mismatch exits 1 and reports
opaque item hashes and field names without exposing input values. The
checkpoint contains synthetic content and its checksum detects corruption.
Keep it private. The command accepts only the Kakao fixture scope, limits
each file and checkpoint to 8 MiB and stages at most 1 MiB of assets per page.
It never loads workspace settings or contacts a provider.

### Reference provenance

The [two pages](fixtures/io/compare/) contain synthetic managed, disabled,
missing, ambiguous and unregistered room controls plus a message outside
the seven-day window. Two messages share a timestamp and body with distinct
native IDs. The second page adds one reply. The expected outputs were
captured independently with CPython 3.11.15 and PyYAML 6.0.3. Both captures
were repeated with identical outputs. The incumbent sources were
`_meta/scripts/kakao_fetch.py` (SHA-256
`0e7cc96433a77d1269835842461f1ca03f1dc42bb2f01e34043508c1fb4bb902`)
and `_meta/scripts/_chatindex.py` (SHA-256
`98db8659410d31aba05c5320667062bbeb1c5ab079288b4743de1e85570daff6`).
Tests consume the pinned JSON directly.

To reproduce the capture with those sources, use a fresh temporary root
per page. Set `io.providers.kakao.relay_root` to a synthetic `bus` inside
that root and `channels.managed.kakao.surfaces` to the page registry.
Write `{"rooms": page.rooms}` to `bus/rooms/rooms.json`. Put each envelope
in `bus/messages/<room_slug>/<YYYY-MM-DD>/<HHMMSS>-<hash8>.json`, using
the local sent time and the first eight hex digits of SHA-256 of the
UTF-8 message ID. Freeze both modules' `datetime.now` to the page's KST
`now` and call `kakao_fetch.run(root, cfg, Namespace(window_days=page.window_days, dry_run=False))`.
Record `inbox/auto/kakao/_index.json` as `index` and the sole row of
`inbox/_state/sync-cursors.jsonl` as `cursor`. The separate
`assets/sample.txt` contains the 13 ASCII bytes `fixture bytes` without a
newline. The compare command checks it against the captured metadata.

## Channel skills and filing

```sh
cargo test --locked --offline -p achan-core --lib -- item:: scan:: --test-threads=2
cargo test --locked --offline -p achan-cli --test cli -- skills:: item:: mcp:: io:: --test-threads=2
python3 scripts/compare-skills.py
```

Use a fresh disposable workspace with only synthetic files. The fixture
marker is a regular file named `.achan-filing` at its root, with the exact
bytes `synthetic-v1` and a single LF. Never add this marker to an existing
inbox. Preview needs no marker. The tests keep the original file and
simulate interruption by exiting a child process at successive publication
steps. They test refusal of changed inputs and stale fingerprints, the
new name preview and recovery of a partially published group. The nested
cases build a folder of originals by moving imported files, because intake
itself creates only flat items.

The live filing tests set `inbox.filing: live` in a temporary copy without a
marker. They cover each value of the key, an interruption at every step,
turning the key off before every publication, claims of another tool and the
counts in `achan doctor`. Never set the key in a real workspace for a test.

The delivery fixture suite checks zero program starts without approval
and one attempt for an unknown outcome. A refused bound read has a direct
command decoy. The seven tool routes are exercised with synthetic
programs in `tests/cli/delivery/external.rs`. The exported examples
exercise the desktop schemas. These checks do not launch a desktop app,
link a host skill, authenticate, schedule work or contact recipients.

The comparison script needs the six original skills available via
`askill resolve`. It reads fixed files and scores stored selections.
See the [measurement protocol](../docs/skills.md#offline-comparison) before
interpreting its results.

## Provider discovery

Run `cargo test --locked --offline -p achan-core -p achan-cli io:: -- --test-threads=2`.
The [inventory](fixtures/io/inventory.json) pins the 47 literal operation
names from the four IO skills, their workspace examples and additional
configured capability names. The inventory test separately enumerates
operations described in prose or specified for subsequent phases. It checks
both sets against the catalog, including delegated and unsupported entries.

The CLI tests build temporary primary and split configuration files. They
compare the tree before and after discovery, set a private home and search
path, and use a Unix executable that leaves a marker if launched. Inputs
contain synthetic account, path, payload and unknown-operation markers.
Tests check both output streams for disclosure, reject symlinks on Unix,
and distinguish an absent grant from unknown readiness. Scope hints are
synthetic. The tests need no external software, credentials or relay.

## Recorded provider reads

Run `cargo test --locked --offline --workspace read:: -- --test-threads=2`.
The [CLI tests](cli/read.rs) use synthetic pages and grants only. The
[reference guide](fixtures/io/read/proof/README.md) documents the frozen
seven-day window ending at `2026-01-10T12:00:00+09:00`, the independent
proofs and the Telegram and legacy Teams index expectations.

Run this example from the repository root with `achan` v0.1.3 or later
on `PATH` and Python 3. It uses the expected handle from the
Drive proof. Keep the temporary directory private and its files stable.
Use no real logs, credentials or services.

```sh
copy=$(mktemp -d) &&
handle=$(python3 - "$copy" <<'PY'
import json, sys
from pathlib import Path

root = Path(sys.argv[1])
fixtures = Path("tests/fixtures/io/read")
cases = json.loads((fixtures / "records/cases.json").read_text())
case = next(c for c in cases if c["source"]["operation"] == "drive.download")
proof = json.loads((fixtures / "proof/drive.json").read_text())
s = case["source"]
scope = {k: s[k] for k in ("provider", "operation", "account", "resource")}

def save(name, data):
    file = root / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(json.dumps(data))

(root / ".achan-read").write_bytes(b"achan-read/v1\n")
save("workspace.config.yaml", {
    "inbox": {"root": "inbox", "channels": {"gws": {"provider": "gws", "kind": "file"}}},
    "io": {"providers": {"gws": {"enabled": True, "capabilities": ["drive.download"]}}},
    "channels": {"managed": {"gws": {"surfaces": [{"id": s["resource"], "enabled": True}]}}}
})
save("read.json", {"schema": "achan-read/v1", "now": proof["cursor"]["last_run_at"],
                   "window_days": 7, "sources": [s]})
save("grants.json", {"schema": "achan-grants/v1", "grants": [
    dict(scope, verified=True, scopes=[])]})
save("pages/gws-drive-download/0.json", dict(scope, schema="achan-read-page/v1",
     token="0", next=None, complete=True, rows=case["rows"]))
save("references/gws-drive-download.json", {"proof": proof, "envelopes": case["envelopes"]})
print(proof["handles"][0])
PY
) &&
achan --workspace "$copy" compare --source gws-drive-download --json &&
achan --workspace "$copy" io read gws drive.download --source gws-drive-download --json &&
achan --workspace "$copy" collect gws --json &&
achan --workspace "$copy" collect gws --json &&
achan --workspace "$copy" stage "$handle" --json &&
achan --workspace "$copy" stage "$handle" --json
```

Compare checks envelopes, handles, file digests, the cursor and any chat
index without writing. Expect one handle in `sources[0].handles` and zero
additions. Manual receipts stay under `inbox/_state/reads/manual/`. The
first managed pass reports one addition, the second zero. The two stage
outcomes are `staged` and `replayed`, with one intake receipt.

Each source needs a declared operation and a verified grant matching the
provider, account, operation and resource, including the team ID for
Teams channels. Managed collection also checks enabled surfaces and
exclusions. A denial or expired session never triggers login. Telegram
requires complete history and media from `telegram-helper/v1`. Each
source allows up to 16 pages, 4,096 rows and 8 MiB of responses, with
1 MiB and two seconds per helper call. Downloads are limited to 128 KiB.

`io describe` counts enabled surfaces once per configured group under
`channels.managed`. Google Workspace reads use `gws`, Microsoft 365 reads
use `mso` except for `teams.*`, which uses `teams`, and Telegram uses
`telegram`. The separate `gchat` group contributes to Google discovery.
It cannot authorize a Drive or mail read. Likewise a Teams grant cannot
select a mailbox with the same resource ID. Provider reports include the
combined count. The selected operation still needs its own group, resource
and grant. Every read, compare, collect and stage JSON report includes a
`pairs` array, empty when no pair can be established.

Collection validates a whole source before publishing its artifacts,
then its index under `inbox/auto/` and finally its checkpoint under
`inbox/_state/reads/`. Under `inbox/auto/mso/teams/`, each source has
its own legacy Teams index and the message and roster files it references.
An in-window channel reply retains its same-channel root even when the
root predates the window or arrives on a later page. The
[two-page recording](fixtures/io/read/chat/teams_channel_window.json)
keeps reply 704 and root 701, excluding unrelated root 702 and old reply
703. A missing or future root holds the source. A saved copy from a
previous pass cannot supply the missing row.

The first observation keeps the original scope and ID handle. If a later
validated observation changes the content, its handle hashes the compact
JSON array of `achan-read-version/v1`, the first handle and the new
binding digest. Both receipts remain selectable. Repeating a version
reuses its handle. Manual and managed reads share immutable bytes and
check the first and current versions before accepting a change. Conflicting
rows in a single pass or damaged committed bytes block publication.
An explicit stage still deduplicates by native identity, so staging a
different version neither replaces the first intake nor creates a second.

A staged mail message is also compared with the keys another collector may
have recorded for it, in receipts, pending items and settled items:

| Recorded key | Compared with |
| --- | --- |
| `gws:`, `mso:`, `message-id:` or `msgid:` + Message-ID | the Message-ID, without brackets, white space or case, from either mailbox |
| `gws:` or `mso:` + native ID | the exact native ID in that mailbox |
| `gmail:` + native ID | the exact Gmail ID |
| `gmail-thread:` + thread ID | the Gmail thread, which only holds the message |

Any message key makes the stage report `replayed` and writes nothing. One
case differs: when achan already published this message and only its receipt
is missing, a replay writes that receipt and no second item. A thread key
alone, or a message key only in a status row, stops the stage with
`conflict`. An attachment staged on its own carries no Message-ID and is not
compared with these keys.

### Receipt history and recovery

Small checkpoints retain the original format. When a scope exceeds
2,048 entries across receipts and latest-version references, the next
successful write moves those entries into immutable pages under a sibling
`<scope>.history/` directory. Each leaf holds at most 512 entries. A
lookup follows the handle's hex digits and checks each page against its
SHA-256. Later updates write just the changed paths. The checkpoint
commits the root hash last. Only a changed root can trigger cleanup. The writer
holds its lock until cleanup finishes and deletes files only after the
checkpoint is durable. A full sweep verifies both trees and the entire
directory. To spread that cost across updates, the next sweep skips one
root change per 64 distinct pages reachable from the two roots, up to
four changes. The same cap applies to existing countdowns. Skipped
changes incur no sweep reads and can retain extra generations. A sweep
itself still takes time proportional to history size. Old checkpoints
remain readable. Older binaries reject checkpoints containing the optional
checksummed `sweep_in` countdown. Each scope retains
all pages reachable from the previous and new roots, including shared
pages and older receipts. A replay with the same root keeps both
generations. Manual and managed reads keep separate directories.

A killed writer can leave a temporary page. In the history directory,
reserve `.tmp` followed by exactly six ASCII letters or digits for the
writer. A sweep can remove these regular files only when their modification
time predates the lock attempt. Newer files block that sweep.

An incomplete traversal, unknown file, invalid page or unsafe link skips
cleanup. The committed checkpoint keeps the sweep due until cleanup
succeeds and the writer atomically saves the new countdown. A blocked or
interrupted sweep leaves intake valid and retries on the next root change.
The sweep checks every name and file type in the directory before it reads
a page, so an unknown file costs one directory listing per retry. A page
that fails verification still costs a full traversal.

A blocked sweep adds `cleanup` with the cause to that source's result, and
the text output prints a note. `ok`, the exit code and the receipts do not
change. No cause justifies restoring an older checkpoint, which would roll
back the intake just saved.

- `unsafe`: remove unknown files and links from the source's history
  directory. Check that the checkpoint is a regular file.
- `storage`: check free space and permissions, and that the checkpoint exists.
- `stale`: the checkpoint changed right after it was saved. Find the other
  writer, such as a file sync tool, before collecting again.
- `mismatch`: every page the checkpoint needs passed, but another file with
  a page name failed its check. Move aside files whose SHA-256 differs from
  their name. If all match, move aside any file that `achan` did not write,
  including a valid page saved with different JSON spacing.
- Any other cause: a page the checkpoint needs is missing or damaged.
  Restore only that page from a backup. Its name is the SHA-256 of its bytes.

A missing or damaged referenced page reports `digest`. Restore the verified checkpoint, history and
artifacts together. A provider download with mismatched bytes also reports
`digest`. Verify the download against its SHA-256 and retry with a corrected
recording. Check storage access separately for `storage`.

After interruption, retry the recording. A file or history page alone
cannot authorize staging. If a first observation changed before retry,
the revised row gets a separate handle and the incomplete bytes stay
unselected. Damage to committed artifacts or a referenced history page
still blocks the affected lookup. Preserve the checkpoint, its history
directory and the artifacts together when moving or restoring a copy.

The recovery tests fill a legacy checkpoint to within one entry of its
8 MiB limit, interrupt rollover, damage a page and verify old, revised,
pending and terminal selections. Separate interruptions after each
Teams message or roster file and the Teams and Telegram indexes verify
the published reader view, refusal before checkpoint and replay after retry.

On a partial pass, inspect each source's error. Successful sources keep
their checkpoints. Retry the same recording after an interruption.
Staging requires a committed receipt and matching bytes. The shared
`sync-cursors.jsonl` and downstream digests stay unchanged.

## Agent Suite manifest

`manifest_matches_suite_schema` checks the CLI output against the
[pinned schema](fixtures/tool-manifest-v1.schema.json) and requires exactly
`name`, `version`, `skills`, the read-only `mcp` declaration and `consolePlugin`.
The schema comes from
[Agent Suite v0.1.28](https://github.com/STAIxBWLB/agent-suite/blob/86fc9b3c0c9d0e15fe925f0056f8406607f4bb43/contracts/tool-manifest-v1.schema.json)
at commit `86fc9b3c0c9d0e15fe925f0056f8406607f4bb43` with SHA-256
`9a5fb8a1c8a01ff842f07d8c9c8678269e2a93c392dbc07939ce4d869733e632`.
The test embeds the file and uses the validator with external retrieval
disabled. Run both manifest checks offline with
`cargo test --locked --offline -p achan-cli --test cli -- --exact manifest_matches_suite_schema manifest_help_without_workspace --test-threads=2`.

## Read-only MCP

Run `cargo test --locked --offline -p achan-cli --test cli -- mcp:: manifest_matches_suite_schema --test-threads=2`.
The tests launch the binary over pipes, compare discovery with the pinned
manifest contract and check that the workspace stays unchanged. They use
synthetic receipts, a custom queue and manifest filename, and a PDF with
a marker in its author field. They check counts and IDs, metadata value
redaction, write-tool refusals, malformed frames and workspace boundaries.
Both status and pending queries refuse a queue with missing intake evidence.
Valid JSON at exactly 1 MiB succeeds with LF or CRLF. One extra payload
byte fails and the next request still succeeds.
The session tests distinguish invalid initialization from an unknown method
and verify that a rejected protocol version keeps its JSON type in the
error response. A retry with a supported version succeeds.
The Unix cases include links to an external file, directory and config.

## Signed owner requests

Run the CLI cases with `cargo test --locked --offline -p achan-cli --test cli -- request:: --test-threads=2`.
They need local OpenSSH with `ssh-keygen -Y sign` and `-Y verify`. Each
fixture creates disposable Ed25519 keys in a temporary directory, disables
agent use and signs only synthetic JSON. No keys are checked in.

For #29 AC1 the tests compare workspace snapshots around refusals, including
missing and foreign signatures, wrong namespace, edits, signed forwarding
flags, invalid times, path overlap, damaged history and malformed objects.
Signed fixtures use the current UTC time. The lifetime test rejects 3600
seconds plus one second or one nanosecond, accepts exactly 3600 seconds
with the same ID, then refuses replay. Expired and future requests use
short intervals to exercise their own refusal reasons.
Unix cases also cover symlinks and an absent or unsupported verifier.
For AC2 two CLI processes race on one signed ID. Exactly one records it.
Copying the files or signing changes under that ID still yields `duplicate`.
The ledger and diagnostics exclude request text, raw IDs and keys.

For #29 AC3, `status_projects_only_counts_and_state_and_consumes_unavailable_queries`
checks exact JSON and human answers with synthetic item text, file names,
receipt notes and cursor data. Removing the intake receipt must yield only
`unavailable` and still consume the signed ID.
`status_requires_verified_exact_content_and_shares_intake_replay_history`
checks both directions of the command mismatch, near matches, unverified
queries and replay across commands. The tests check both output streams.
Separate cases check missing workspace and config messages, distinguish
I/O failures and keep channel details out of signed queries when drop
paths cannot be read. With the owner-request policy enabled, the tests
reject non-ASCII drop, state, queue, terminal, receipt, cursor and signer
list paths, including a lookalike spelling of the replay ledger name.

Run `cargo test --locked --offline -p achan-core -- request:: --test-threads=2`
for the clock boundary and expiry just before ledger replacement. The Linux
CLI job exercises OpenSSH. The Windows core job uses only the clock test
for this feature and requires no SSH installation.

## Channel status and Inbox refresh

Run the CLI checks and API 1 panel test from the repository root with
Rust 1.93 and Bun 1.5.0. No console registration is needed.

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p achan-cli --test cli -- channel_status manifest_matches_suite_schema --test-threads=2
bun test tests/console.test.ts
```

The CLI checks use a custom queue and cursor path, mixed timestamp
offsets, a malformed time, unassigned rows and a missing receipt. They
compare all workspace bytes before and after each read. The panel test
stages the debug binary beside the declared module in a temporary package,
imports a synthetic file, and renders the browser module with a test host.
It checks the launch workspace, counts, UTC time, action refusal and error
display. Only the console requests snapshots. A second test passes the
workspace as Agent Console 0.4.5 does, with and without `ACHAN_WORKSPACE`. It
also checks that a directory that is gone or moved starts no program and that
no path is shown.

To test the two files of a release archive instead, unpack it and name the
directory:

```sh
ACHAN_PACKAGE=/path/to/unpacked bun test tests/console.test.ts
```

To check desktop refresh separately, create a temporary workspace with
`tests/fixtures/workspace.config.yaml`, an empty `inbox/items/pending`
and a synthetic `sample.txt` at the workspace root, outside the watched
drop paths. Start Maru's Inbox watcher on that workspace. Confirm a file
created directly under pending produces an `inbox://file_events` batch.
From the temporary root run `achan drop import sample.txt --channel incoming --json`.
Check for a new pending manifest and a separate event batch within five
seconds, then repeat the direct-file control. Check that the open Inbox
refreshes without a manual rescan. A successful CLI read alone does not
establish desktop refresh.

## Historical receipts without an event

Run `cargo test --offline --locked --no-fail-fast -p achan-core -p achan-cli --test intake --test cli receipt -- --test-threads=2`.
The synthetic logs mix CRLF records, unknown fields, nonstandard events
and a final row without a newline. Both `status` and `doctor` count the
rows without modifying the workspace. A permitted append keeps every
original byte and inserts a newline if needed.

An explicit `event` must be a nonblank string. Only receipts without
`event` can use the following historical forms. Each needs a nonblank
`channel` and a timestamp. Both schemas accept RFC 3339 timestamps in
`at`, `ts` or `processed_at`. Untagged rows also accept RFC 3339 timestamps
in `received_at` or `done_at` and a calendar date in `processed_at`
(`YYYY-MM-DD`, with no inferred time or zone).

| Schema | Evidence |
| --- | --- |
| Untagged | `status` with `id` or `item_id`, optionally with an `action` |
| Untagged | `action` equal to `route`, with both `src` and `dst` |
| `inbox-receipt/v1` | `action` and `items`, with matching `count` if present |
| `inbox-receipt/v1` | `status` and `destinations` |

Lists of items, files or destinations must contain nonblank strings and
cannot be empty. Untagged historical rows also accept a nonnegative integer
in `files`. A file count supplies no identity. A supplied `dedupe_key` must
be a nonblank string. When both `id` and `item_id` appear they must agree.
A supplied `count` must be a nonnegative integer and must match the length
of `items` when present, including on explicit events.
Incomplete records, other schema versions and malformed cursors still
block inspection. No action or status proves intake, approval, delivery
or completion. A pending item still needs an explicit intake or ingest event.

Every receipt now requires unique top-level field names. Previously, a
row with an explicit `event` could repeat a field and the reader kept its
last value. To prevent a second event, schema or ID from hiding conflicting
evidence, `status`, `doctor` and import now reject such rows. The tests
repeat `event` and `item_id` in explicit-event rows and check that `status`
and `doctor` report the error without changing the workspace.

An overlapping item ID, provider key or digest blocks a new import or
receipt repair. Recovery checks the original manifest's file hashes
even if the retry supplies different bytes. A record without any ID or
key blocks writes on its channel because a filename alone cannot identify
an event. Keep the originals for separate reconciliation. There is no
automatic conversion.

### Read-only receipt diagnostics

Run `achan doctor --receipts --json` in a synthetic workspace. The command
scans every nonblank receipt row, including rows after an error. The
`receipts` object reports `total`, `accepted` (`events` plus `historical`),
`held` and `reasons`. Each held row contributes only its first failure.
For example, the seven synthetic rows in #53 plus one valid event give
eight rows, six accepted and two held. The held rows contribute one
`missing_scope` and one `count_mismatch`. No row text, IDs, paths or
channel names appear in the diagnostic.

The diagnostic exits 0 only when the log and ordinary inbox checks pass.
Held rows or other inspection failures give `ok: false` and exit 1.
Omitting `--json` with `--receipts` gives usage exit 2. Ordinary
`status --json` still reports `ok: false` with exit 0 on inspection failure,
and `doctor --json` exits 1. A partial scan never authorizes a write.

### Read-only pending diagnostics

When pending items explain a failed inbox check, `doctor`, `status` and
`doctor --receipts` add the same counts. In JSON the `pending` object
reports `total`, `accepted`, `held` and `reasons`. Each held entry counts
once, under the first cause that applies:

- `linked`: the entry or its manifest is a symbolic link.
- `name_collision`: another pending directory has the same name after
  Unicode normalization (NFC). All of them are held.
- `missing_manifest`: the directory has no manifest.
- `invalid_manifest`: the manifest cannot be read or parsed.
- `id_mismatch`: the directory name is not the item ID. A name that differs
  only in Unicode form (NFC or NFD) is accepted when the ID opens that same
  directory, which is checked on Unix only.
- `missing_receipt`: the ledger has no intake receipt for the ID.

No ID, name or path appears. The command changes nothing: compare the
original source before restoring a manifest or renaming a directory.
A file system holds either both Unicode forms or one, so the CLI tests
check the case the current one allows and a unit test covers the rule.

### Unreadable settled items

An import must read the manifest of every item in the four terminal
directories before it can call an item new. A manifest with broken YAML or a
symbolic link therefore refuses every new import. `doctor` reads the same
files by the same rules and exits 1. Both commands name the first such item
directory in name order, relative to the inbox, and the step that clears it.
JSON carries them as `terminal.path` and `terminal.error`. In the path, a
backslash is doubled and bytes of a name that is not UTF-8 appear as `\xNN`.
A manifest that is not a regular file is refused the same way. One that cannot
be opened is a plain file error, so `terminal` then has no path. When a pending
item is held too, `doctor` reports both, because the replay a held item needs
would be refused. `drop import --json` prints an object on failure only when it
can name the item. `doctor --receipts` reports `terminal.error` without the
path, also when the receipt log is unreadable. It needs a workspace that
loads: a configured path that cannot be checked gives that error alone. A drop that the receipt log or a pending item already records stays a
duplicate. `status` does not read these directories. Empty, partial and missing
manifests stay accepted. No command repairs a manifest.

## Private pre-cutover check

This separate check requires authorization and a frozen copy. It is outside C1.

- Have the incumbent take one consistent snapshot of configuration, every item
  state, the receipt log and the cursor log. Keep it read-only in private storage
  outside any checkout. Record file counts and digests privately.
- Use an isolated offline runner. Read files directly from the snapshot. Never
  resolve a copied config's absolute paths against a live workspace.
- Feed each manifest to `Manifest::parse` and both logs to `Ledger::parse` with
  their respective log kinds. Write `as_bytes()` only to a separate private tree.
  Compare the relative file set and bytes against the frozen originals.
- Independently compare ordered row counts, item IDs, event spellings (including
  nonstandard events), all fields and each channel's cursor history. Recheck
  source digests. Any parse error, missing file or mismatch blocks cutover.
- Share only aggregate pass/fail counts. Keep originals, differences and
  identifiers private. This comparison does not switch writers.

## Drops first imported without a provider ID

A digest-only record blocks every later provider ID with the same bytes,
even on a different channel or with a different provider. The digest cannot
identify which event supplied the file. The tool has no way to resolve this
ambiguity yet. Check whether the earlier import represents the same event.
If the events differ, keep the source file. This version cannot import it.

When a provider ID is available, supply it on the first import. Distinct
provider events can then carry identical bytes.

## Writer coordination

Run imports only in an isolated workspace. Every writer must hold the same
exclusive lock at `inbox.paths.state/achan.lock` throughout the read and publish
sequence. The importer replaces the receipt log atomically. An independent
append that bypasses the lock can be lost. Keep the incumbent as the only
writer in the live workspace during comparison.

After a process crash, replay the original drop. The importer recognizes
published items and restores a missing receipt. Unpublished temporary copies
can remain in private state storage. Keep those copies private.

## C1A meeting source sessions

Use a synthetic workspace with `workspace.config.yaml` and the same inbox lock
as C1. Run `cargo test --locked --offline -p achan-cli --test meeting` and
`cargo test --locked --offline -p achan-meeting`. The legacy fixture contains
a session, a confirmed revision, immutable original bytes and a correction
example. Tests materialize these in a fresh temporary workspace.

- `achan meeting import note.md` reads a workspace TXT or Markdown file.
  `achan meeting import - --kind transcript` reads UTF-8 from stdin. Each
  import creates a new session and accepts up to 2 MiB.
- `list`, `show <id>`, `path <id>`, `version <id> <version>` and `examples`
  only read. Use `--json` for the full revision, source IDs and SHA-256 values.
- `achan meeting suggest <id>` reads one JSON object from stdin. Supply
  `id`, `sourceId`, `baseRevision`, `baseTextHash`, `before`, `after`, `category`,
  `reason`, `evidence` and `required`. Copy the revision and current source
  text hash from `show`. The passage must occur exactly once.
- The CLI cannot decide or confirm. A trusted human-facing host must provide
  the library's verifier for the exact session, revision and action. The host
  owns authentication. The tests use synthetic verifier callbacks. There is
  no live identity integration or desktop change in this phase.
- `list` skips a session it cannot read and keeps valid ones visible. JSON
  output adds `partial` and an `unreadable` count. Human output adds a
  "Partial scan" section. Names, paths and contents of skipped sessions are
  never printed. A missing workspace or unreadable sessions directory still
  fails. `show`, `path`, `version` and `suggest` stay strict for a damaged
  session. Inspect it privately, restore it from backup or remove it.
- Single writer: the offline CLI takes the inbox lock, but the desktop app does
  not share it. Close the desktop app before `import` or `suggest`. Before
  publishing, the CLI rechecks the stored revision and original hashes and
  refuses a stale write with a conflict, leaving the other revision in place.
  That recheck does not serialize a writer that skips the lock, and a later
  publish by that writer can still overwrite this one. Shared writer
  coordination with the desktop store remains a prerequisite for desktop
  adoption.
- Failure guidance separates workspace access, damaged session state, lock
  contention, a failure before publication (nothing changed) and uncertain
  durability (the update may already be visible but a directory sync failed).
  After a publication failure, fix free space or permissions and retry. After
  a conflict, run `show` again and retry only with the revision and hash it
  reports. After a durability failure, run `list` or `show` first, because an
  import may already have created its session. A rejected suggestion request
  leaves the session unchanged.

## C2A offline OCR

On macOS run `cargo test --locked --offline -p achan-cli --test ocr -- --test-threads=2`.
The test generates [synthetic inputs and reference crops](fixtures/ocr/README.md)
in temporary storage. It runs the CLI with network access denied, checks both
output streams for markers, and compares the saved text, boxes and PNG pixels.
On other platforms the test checks help and refusal without file creation.

- Select one-based pages with comma-separated numbers and inclusive ranges.
  Duplicates run once in document order. A text layer with usable line bounds
  bypasses Vision for that entire page, including any pictures on it.
- ImageIO applies image orientation. PDF rendering targets 300 dpi. Both
  raster paths cap the longer edge at 4096 pixels. Language hints default to
  `ko-KR,en-US` and apply only to Vision.
- Each JSON line gives `page`, `source`, `text`, normalized `x,y,w,h`, confidence
  `conf` rounded to hundredths and up to two alternatives in `alts`.
  Markdown groups cells that share a visual row from left to right.
- A scan line at or below `--flag` (default 0.30) also gives a `crop` path.
  Crops add 1% of the page on each side, clipped at the edges. The two-column
  sample has obscured strokes to exercise the cutoff across model revisions.
  The separate threshold-1 case guarantees coverage even on confident scans.
- Use `--clip PAGE:TOP-BOTTOM` alone for a full-width band. Bounds are fractions
  down from the top of the displayed page. No recognition runs in this mode.
- The standalone writer locks the workspace directory and creates a fresh
  owner-only output directory. It leaves the source and inbox untouched.
  Handled failures remove the run directory. A killed process can leave a
  partial directory, so rely only on paths reported by successful commands.

## C3A metadata checks

Run `cargo test --locked --offline -p achan-cli --test sanitize -- --test-threads=2`
after caching dependencies. Tests use generated inputs and the small synthetic
producer files below. The installed-tool HWP and HWPX test runs when `ahwp` is
available. A Unix test simulates missing support and failed final verification.

`clean` means every component was recognized under the format policy, with
no metadata fields and no refusals. `container_data` counts data discarded
by the rewrite. It makes the input non-clean but permits a verified copy if
no refusals apply. An unrecognized component that would survive gives
`unchecked` and blocks publication. Specific labels such as `people`, `comments`, `signed`,
`tracked_changes`, `protected` and `local_path` help explain refusals.
Malformed, encrypted or oversized files can fail before a report is available.
Only a successful, clean report passes. Reports use fixed keys and counts,
including `other_property` for arbitrary property names.

`strip` inspects the original, writes a private candidate, reopens and inspects
it and compares the input bytes again before no-clobber publication. Existing
destinations (including hard links), symlinks and parent traversal are rejected.
Unix writers lock the workspace directory. Other processes must keep workspace
directories and links stable throughout the operation.

Review body content separately, including hidden text, formulas, field codes,
alternative text, sheet and style names and allowed link addresses. Embedded
color profiles are outside this policy. No URL is fetched.

### OOXML

Supported desktop structures include Word glossary documents and their
settings and styles, Excel worksheets with saved print settings and
PowerPoint slide and notes layouts. See the [schema source and field
decisions](../crates/achan-sanitize/src/package/SCHEMAS.md). Unlisted
components still block stripping. Template formats are outside the CLI.

- The [part table](../crates/achan-sanitize/src/package/parts.txt) defines the
  format, path pattern, relationship type, content type and XML root or image
  format. `@` means the format directory, `#` a number and `*` in an image
  filename a single nonempty basename. Every part must be reachable from
  `_rels/.rels`. Relationship files belong to reachable sources. Content
  types must agree with the part table. Orphans, bytes before or after the ZIP,
  explicit directory entries and unlisted binary parts prevent stripping. Local and central ZIP
  headers must agree on member names.
- Fresh ZIP headers discard extra fields and comments. Each local or central
  header containing extra data counts once in `container_data`, as does each
  archive or member comment. The inspector also counts each interior gap
  between ZIP records and each unused tail after a DEFLATE stream within
  its declared payload. Document comments still block publication.
- The inspector checks local records and central directory entries in
  physical order, including 32-bit data descriptors with or without a signature.
  Overlapping records and inconsistent descriptor flags, CRCs or sizes
  block publication. Stored and DEFLATE members must decode to the declared
  size and CRC within the shared expansion limit.
- Internal targets must resolve to package members. External relationships
  can only be hyperlinks with parsed HTTP, HTTPS or mailto URIs.
- The [namespace table](../crates/achan-sanitize/src/package/namespaces.txt)
  maps URIs to stable aliases. [Declaration-only URIs](../crates/achan-sanitize/src/package/declarations.txt)
  from the [Open XML SDK namespace registry](https://github.com/dotnet/Open-XML-SDK/blob/v3.5.1/data/namespaces.json)
  permit unused Office declarations. Using their elements or attributes
  still blocks publication. XML comments, processing instructions and
  unknown namespaces are refused. Each section of the
  [vocabulary table](../crates/achan-sanitize/src/package/vocabulary.txt)
  lists accepted elements and their attributes under a specific part root.
  This includes settings, styles, themes, the workbook, presentation and
  properties. Add a synthetic test with each new table entry.
- Body roots marked with a leading `*` use the shared `[*]` vocabulary and the review,
  identity and protection checks in [the walker](../crates/achan-sanitize/src/package/office.rs).
  Element rules use both namespace URI and local name. A DrawingML
  `moveTo` draws a path and passes. A WordprocessingML `moveTo` is a
  tracked change and blocks publication. Headers, footers, notes, drawings
  and charts use the same checks. Plain table layout, worksheet
  `sheetProtection` and inactive workbook protection survive. Review comments,
  Word and spreadsheet revision markup, Word author attributes, named
  permissions, personal workbook views, document or workbook protection
  and signatures block copies.
  SpreadsheetML `cellMerge` is refused as a tracked change. Ordinary merged
  cells (`mergeCells` and `mergeCell`) survive.
- Cleaning replaces the standard core, application and custom property parts
  with empty roots. [Identifier rules](../crates/achan-sanitize/src/package/identifiers.rs)
  count Word document, revision and numbering context IDs and Excel application,
  calculation and theme versions. Stripping removes the corresponding XML
  ranges from settings, styles, numbering and the workbook. The remaining
  XML bytes, including layout, compatibility settings, sheet and style
  references and the datastore binding of an empty bibliography, stay intact.
  Revision attributes in body parts (such as `w:rsidR`) can remain.
  Retained JPEG and PNG media must already pass inspection. Metadata in
  them gives `embedded_metadata`. The writer drops package previews and
  printer settings with their relationships, overrides and print references.
  Excel keeps orientation, paper size and scaling when only the printer
  relationship is removed. Word keeps unbound content controls, local
  glossary references and drawing fallbacks. Review control aliases, tags
  and labels as body content. Data bindings, attached templates, opaque
  VML payloads and populated custom XML stores remain refused.
  It reports `theme_family_id`, `glossary_id`, `thumbnail`, `printer_settings`, `saved_folder_path`,
  `revision_pointer`, `sheet_uid`, `chart_tracking_id`, `creation_id` and
  `modification_id` separately. Each retained relationship reference must
  have a matching ID in its source part's relationships.
- Word may include a childless bibliography `Sources` with only `SelectedStyle`,
  `StyleName` and `Version` attributes. Item properties may contain just the
  datastore UUID and bibliography schema references. Populated stores, other
  custom XML, macros, embedded workbooks (including those behind charts), OLE,
  unlisted styles or extensions, non-JPEG/PNG media and even empty comments
  parts are outside the current tables.

### PDF

Run `cargo test --locked --offline -p achan-cli --test sanitize pdf:: -- --test-threads=2`
for [PDF integration tests](sanitize/pdf.rs). The workspace suite also
tests an invented key against each dictionary in the [role table](../crates/achan-sanitize/src/pdf/roles.rs).

- The [raw reader](../crates/achan-sanitize/src/pdf/raw.rs) consumes the
  header, objects, cross-reference sections, trailers and revision endings
  in file order. It validates offsets, object numbers, generations and the
  previous-section chain. Ambiguous syntax, duplicate dictionary keys and
  unaccounted tokens cause refusal.
- A version line may be followed by a four-byte binary marker with each
  byte at least 128. Extra header data, prefixes, suffixes and structural
  comments count as `container_data`. One optional line ending belongs to
  the final `%%EOF`. The reader respects string escapes and stream lengths.
  Comments inside page streams are body content and survive.
- Previous revisions, superseded or unreachable objects and unrecognized
  trailer keys also count as `container_data`. The report uses fixed names
  for Info fields, `document_id` for trailer ID and `xmp` for metadata
  streams. A removed object must not remain reachable in another role.
  Encryption and signatures prevent publication.
- The walker checks retained dictionaries by role, including pages,
  outlines, name trees, links, actions and resources. Only internal
  `GoTo` and HTTP, HTTPS or mailto `URI` actions pass. Unlisted keys,
  forms, optional layers, attachments, non-link annotations and Type 3
  fonts block copies. The supported stream filters are `FlateDecode`,
  `ASCII85Decode`, `ASCIIHexDecode` and a lone `DCTDecode` on a JPEG
  image that passes raster inspection. JPEG 2000 and JPEG filter chains
  are refused. Review font internals, color profiles and body text separately.
- A stream length can refer to one non-negative integer defined directly
  and indexed in the same revision. A reference chain, conflicting length
  or missing definition blocks copying (`indirect_length`).
- Cross-reference streams support unfiltered records and `FlateDecode`
  with optional PNG predictors. The reader checks row sizes, index ranges,
  offsets and member slots. Hybrid references remain blocked (`xref_stream`).
- Unfiltered or Flate-compressed object streams expand before the role
  checks. Each member must match one cross-reference slot and pass the
  same syntax checks as a physical object. Nested streams, `Extends`,
  duplicate definitions and invalid offsets block copying (`object_stream`).
  Other structural errors use `pdf_structure`. The role checks still
  block `PieceInfo`, including inside compressed objects.
- A classic object or a compressed object stream member can be an alias
  (a single indirect reference). It must point directly to an existing
  non-alias object with the exact generation. Chains, cycles and missing
  targets block copying. A failure involving only ordinary aliases uses
  `pdf_structure`, even if the file contains an unrelated object stream.
  A failure involving a compressed alias uses `object_stream`. Its target
  must be defined and selected in the same revision and cannot be replaced
  later. Re-export with direct references to valid targets and inspect the
  new PDF again. After removing metadata, the writer redirects each
  remaining reference to the target and omits all aliases from the copy.
- Structural streams share the 64 MiB expansion budget with any enclosing
  ZIP archive. Limits include 16,384 objects counting compressed members,
  object numbers up to
  100,000, 250,000 parsed values and 48 levels of nested direct objects.
- Stripping writes a single PDF 1.7 revision with a fixed binary marker,
  a new cross-reference table and no Info, ID or XMP. A second reader
  checks page identities and retained stream bytes. The sanitizer then
  reopens the staged file and requires a clean report before publication.

### Other formats

- JPEG and PNG keep the recognized decoding and color data. Other markers
  and chunks count as metadata. Stripping copies the remaining bytes without
  recompressing pixels. Removing EXIF orientation can affect display. Comments
  and signatures block publication.
- HWP and HWPX delegate to `ahwp redact --metadata-only --verify` and a
  separate verification dry run. Titles, previews and other values outside
  the document tool's policy can remain.
- ZIP containers support inspection only. The inspector aggregates supported
  members without extracting them. Inputs and total expansion each have a
  64 MiB limit, with at most 2048 entries per archive and three nested levels.

### Producer fixtures

The [synthetic fixtures](fixtures/sanitize) include default templates alongside
supported variants. `ac4_producer_round_trips` checks source hashes, marker-free
reports and reinspection for six files. It compares OOXML body members,
including headers, footers, sheets, charts and notes. Tests separately
check changed document-level identifiers and unchanged neighboring settings.
`ac4_producer_package_with_extras` adds extra fields to both headers of a
POI document and compares the body after stripping. The python-pptx sample
includes a freeform shape. The container tests check input and removal
counts, marker absence in the copy and a clean second inspection.

| Format | Producers | Exercised features |
| --- | --- | --- |
| DOCX | python-docx 1.2.0 and Apache POI 5.4.1 | Heading, table, header, footer and list formatting |
| XLSX | openpyxl 3.1.5 and XlsxWriter 3.2.9 | Bold, fills, borders, number format, alignment, differential formatting and a chart |
| PPTX | python-pptx 1.0.2 and Apache POI 5.4.1 | Slide text, tables and speaker notes |

`default_template_previews_and_printer_settings_are_removed` checks the
three default packages. The [desktop tests](../crates/achan-sanitize/tests/desktop.rs)
add glossary content, saved folders, printer settings, tracking IDs and
sensitive insertions. To generate synthetic copies for a manual repair-prompt
check, run `cargo test --locked --offline -p achan-sanitize --test desktop desktop_copies -- --ignored --test-threads=1`.
It creates new files under `target/desktop-check/` and refuses overwrites.

The PDF fixtures use pypdf 6.10.2, ReportLab 4.4.10 and Quartz. Tests
compare original hashes and page content after reinspection. The latter
two producers embed subsets of [Gowun Batang under SIL OFL 1.1](https://github.com/google/fonts/blob/main/ofl/gowunbatang/OFL.txt).

To regenerate in an empty directory, pass the path to
`GowunBatang-Regular.ttf` as the first argument to both
[make.py](fixtures/sanitize/make.py) and [make.swift](fixtures/sanitize/make.swift).
Use the listed Python packages and run [Make.java](fixtures/sanitize/Make.java)
with POI and its dependencies on the classpath. Offline tests read the
generated files directly.

To regenerate the matched PDF fixtures, run
[`make-streams.py`](fixtures/sanitize/make-streams.py) from an empty
directory using Python 3.11, pikepdf 10.3.0 and libqpdf 12.2.0. For
example, with the packages cached and `repo` set to the checkout root, run
`uv run --offline --no-project --python 3.11 --with pikepdf==10.3.0 python "$repo/tests/fixtures/sanitize/make-streams.py"`.
The script reads the adjacent synthetic `pypdf.pdf` and writes `classic.pdf`,
`modern.pdf` (object stream and PNG-predicted cross-reference stream),
`indirect.pdf` (forward length reference) and `alias.pdf`. For the last
file it adds an object stream to the classic fixture by hand. The page
resources alias points to a member containing a named Helvetica font.
The Info alias points to an ordinary object. The script checks syntax
without recovery and compares drawing bytes. The Rust tests check
metadata fields, font lookup, page content and clean reinspection.
They parse the serialized copy to check that it has no alias objects
and that references in the trailer, arrays, dictionaries and stream
dictionaries point directly to their targets.

## Release checks

Run `scripts/test-release.sh v0.1.12-rc.1` from the repository root. The
test uses synthetic archives and a fake GitHub CLI. It checks mismatched
versions, changed skill or console plugin bytes, missing signing values, checksum
and smoke evidence failures, draft differences, moved tags and the stable
publication decision.
Fake signing tools check the Developer ID and notarization requirements,
immediate and delayed ticket availability, a missing ticket and a rejected
signature. The test creates no tag or release.

If the publish request fails, the workflow reads back the same release ID
and tag to check whether publication succeeded. A failed tag lookup stops
the run without changing the release. Only a confirmed move to another
commit triggers a return to draft. Check the release and tag before retrying
an inconclusive run.

The release workflow checks the numeric version against the workspace
before building. A tag such as `v0.1.0-rc.1` rehearses `achan 0.1.0`
and leaves the release in draft. The archive and checksum use the full tag.
Each target runs its unpacked binary offline on its own architecture.
Linux uses glibc 2.17. On macOS, `codesign --verify --strict` checks the
unpacked CLI's Developer ID, team, hardened runtime and timestamp. A
second `codesign` check requires an online notarization ticket for the
same team. Only this lookup retries, up to three attempts ten seconds
apart. Both macOS binaries must pass before a stable release can publish.

The smoke test expects [clean.pdf](fixtures/sanitize/clean.pdf) to report
`clean: true` with empty fields and refusals. To regenerate it, run
`achan sanitize strip tests/fixtures/sanitize/pypdf.pdf -o clean.pdf`
from the repository root and compare the result with the committed fixture.
The source is the synthetic one-page pypdf drawing.

## Local provider tools

```sh
cargo test --locked --offline -p achan-cli --test cli -- tools:: --test-threads=2
python3 -IB tests/provider_tools.py
```

The inventory sees decoys on an isolated PATH. The probe tests use
synthetic runtimes and package metadata, including a missing native
payload, timeouts, excessive output and a Python startup hook that must
never run. The operator's optional local version check is documented in
[the setup guide](../README.md#check-provider-tools). It is separate from CI.
CI mocks the public registry responses, checks the complete set of request
paths, and tests a redirect, timeout, malformed or oversized data, a
prerelease, a withdrawn version and older and newer installations.

For the 2026-12-27 comparison we checked 20 Microsoft CLI help screens
including both file command families, plus the Telethon client methods
used by the helper and a synthetic PyYAML read in an isolated environment.
For Google we checked the native version and top-level help, then matched
19 command rows to public [Discovery documents](https://developers.google.com/discovery/v1/using).
Method help can require a discovery fetch on an empty cache. These
checks cover the interfaces only. No login, account access, upload,
external message or change to a shared runtime was tested.

## Telegram session helpers

```sh
python3 -IB tests/telegram_session.py
python3 -m venv <new folder>
<new folder>/bin/pip install --require-hashes -r tests/telethon.txt
<new folder>/bin/python -IB tests/telegram_library.py
```

In the first file, a fake `telethon` module comes first on the path, so no
test reaches the network, an account or a session. Every simulated secret,
path, chat and provider error holds a sentinel that must not appear in a
diagnostic. To test an exported copy, set `ACHAN_SKILLS_DIR` to the folder
given to `achan skills export`.

The second file runs the helpers with the pinned Telethon and its real session
file. Only the sender is replaced. It records each request and answers from
synthetic data, and a socket that connects fails the test. It shows what the
fake cannot: no request for updates at a connect, a scan or a login, the
account's owner restored next to a chat with the same number, and a short wait
that is reported. The helpers replace `_on_login`, a private method, so run it
before another version of Telethon is used.

The prompts, the retry notices and the greeting that Telethon prints during an
interactive login are its own and are not covered.

## Outbound submission

```sh
cargo test --locked --offline -p achan-cli --test cli -- delivery::external:: outbox:: --test-threads=2
python3 -IB tests/provider_send.py
```

The Rust tests run private scripts against disposable signers. The seven
captured frames go through the adapter's input parser with system Python.
Malformed targets are also checked at composition and preparation with
matching synthetic grants. No parser test calls the submission function.
The Python tests replace the HTTPS client and block DNS. No profile or
service is needed. Check the [outbound contract](../docs/io-transports.md#external-submission)
for v2 requests. The examples below describe v1 requests and simulations.

## Kakao queue helper

Run `python3 -IB tests/kakao_send.py` with Python 3.9 or later. The offline
fixtures check the [configuration subset](../docs/skills.md#kakao-queue-helper-configuration)
in temporary workspaces. They cover block keys, lists, one-line collections
outside the lookup path, plain and quoted `relay_root` text, and comments
after keys or values. They check the exact queue folder, refusal of
unsupported lines anywhere in the file without writing or printing the
line, missing settings, an unreadable configuration file and the
`--relay-root` override on invalid UTF-8.

## Signed approval and simulated delivery

Run `cargo test --locked --offline --workspace delivery -- --test-threads=2`.
The [CLI fixtures](cli/delivery.rs) create ephemeral Ed25519 keys outside
each temporary workspace using OpenSSH with `ssh-keygen -Y` support.
The application only verifies signatures. No key, real account, network
access, approval verb or provider transport is required by the CLI.
The tests use the fixture workspace configuration and the following files
relative to that workspace.

- `operator/delivery.json` holds an `achan-delivery-policy/v1` object with
  `revision`, the allowed `principal`, a `required_cc` array,
  `utc_offset_minutes` and `quiet_hours`. Use null for no quiet period or
  `{"start":"22:00","end":"06:00"}` to block from 22:00 through 05:59
  at the configured fixed offset. Equal endpoints are invalid. The trusted
  operator controls this file and `operator/allowed_signers`. Keep both,
  the workspace configuration and the state directory inaccessible to
  writers of incoming requests. Keep directory entries stable while running.
- `delivery/requests/sample.json` contains the request. Set a fresh
  operation ID and a future RFC 3339 expiry for each new example.

```json
{
  "schema": "achan-delivery/v1",
  "operation_id": "example-1",
  "provider": "kakao",
  "account": "fixture",
  "action": "message.send",
  "recipients": ["room"],
  "cc": [],
  "body": "Synthetic text",
  "attachments": [],
  "expires_at": "2030-01-01T00:00:00Z"
}
```

1. `achan prepare sample.json --json` records one immutable plan. The
   fingerprint is SHA-256 of the compact JSON delivery object with sorted
   object keys and ordered arrays. It binds the operation, account, action,
   provider, destination, CC, UTF-8 body hash, expiry, inspected files and
   operator policy. Kakao accepts one room and text only. The synthetic
   `fixture` provider with `mail.send` exercises CC and file checks. Only
   basenames in `delivery/files` are accepted. The sanitizer examines a
   private copy of each file on both prepare and send. Clean metadata
   reports and content hashes are bound together. Limits are 16 files
   and 64 MiB combined. No external document helper is invoked.
2. A separate human surface verifies the plan against the request and
   signs the exact bytes of `delivery/approvals/sample.json` in the
   `achan-delivery-approval` namespace. Its detached signature goes in
   `sample.json.sig` next to that file. The signed object has
   `schema` set to `achan-approval/v1`, `surface` set to `human`, the
   `operation_id`, `fingerprint`, `issued_at` and `expires_at`. The approval
   lasts at most 15 minutes. The earlier expiry governs the attempt.
3. `achan send sample.json --json` simulates once. Quiet hours defer the
   attempt without renewing approval. Under the workspace lock, the ledger
   in `delivery/state/<sha256 of operation ID>/` records the prepared
   plan, in-flight intent, simulated result and receipt in that order.
   Each file is published durably before the next step. A replay can
   reconstruct a missing receipt from the matching simulated result.
   Missing results after intent and inconsistent evidence put the
   operation on hold. Do not retry an unknown attempt under a new ID.

Only the private plan contains recipient and file names. CLI diagnostics
omit paths, names, message text and signer data. MCP exposes no approval
or delivery action. The simulated receipt proves no external delivery.

### Named write simulations

For the provider matrix, run both the delivery command above and
`cargo test --locked --offline -p achan-core io::write -- --test-threads=2`.
Use the same request, signature and file layout. Change the operator policy
schema to `achan-delivery-policy/v2` and add a `rules` array. For example,
use the [channel rule](fixtures/io/write/channel.json) with a request for
`mso`, account `fixture`, action `teams.channel.post`, recipients
`["team-a/channel-a"]`, empty CC and attachments, and synthetic body text.
The v1 simulations retain their original fingerprints and never select a
named provider adapter. Neither policy version enables a live transport.

Each request must match exactly one rule by provider, account, canonical
action and ordered targets. Use exact synthetic identifiers in `recipients`.
Both `enabled` and `granted` must be true. Include required catalog scopes
in `scopes`. A channel post needs its own `ChannelMessage.Send` scope.
The local policy pins the entire rule set, including the fake response,
to the prepared fingerprint. The CLI rechecks the request, policy, files,
signature and clock after writing the intent.

- GWS Gmail and MSO mail drafts and sends require the exact configured
  CC list. In v2, `required_cc` applies only to mail. Non-mail actions
  reject all CC entries. Draft and send grants are separate. Only mail can have multiple
  targets or CC. Each upload requires one inspected file.
- Label, move, category, sharing, settings, OneNote, task, event and text
  operations take a single resource or destination and no files.
  The fake uses the body as opaque data. It never interprets commands.
- One-off Google Tasks create, update and complete and calendar event
  mutations use `owner: "direct"` and `handoff: false` or, for managed
  targets, `owner: "managed"` and `handoff: true`. Managed sync, Planner
  and To Do require the latter. Unknown owners and unavailable handoffs
  block preparation. A simulated handoff records `delegated`.
- Telegram `bot.notify` requires `owner_target` equal to its one target.
  Quiet hours report `quiet_notification` before intent. A provider
  deferral reports `notification_deferred` with a receipt. Telegram and
  Kakao `message.send` simulate one text destination. The default
  simulation publishes no queue entry.

Set `response` to `success`, `rejected`, `deferred` or `unknown` in each
rule. A definite rejection or provider deferral records that outcome in
the result and receipt and returns a failure on every replay. An unknown
attempt leaves the intent on hold without a receipt. Quiet hours before
intent leave the operation unattempted and do not extend approval.

### Verified Kakao queue fixture

Run the [two-workspace tests](../crates/achan-relay-kakao/tests/queue.rs)
with `cargo test --locked --offline -p achan-relay-kakao queue -- --test-threads=2`.
They generate two disposable OpenSSH Ed25519 key pairs outside both roots.
No key or provider credential ships with the fixture.

1. Use the v2 policy with principal `human`, a direct Kakao `message.send`
   rule, `verified_queue` true, `response` set to `success` and one exact chat
   ID. No CC or attachments are allowed. Install the policy independently in
   the sender's `operator` and the receiver's `local` directories. Each
   directory also needs `queue_signers` with exactly two plain public key
   lines for distinct principals `human` and `relay`, and a regular
   `queue_revoked` file (empty for no revocations). Keep all three files
   outside the synchronized bus. The application only verifies signatures.
2. Prepare once. The private prepared plan includes a random v4 UUID bound
   to the fingerprint. Sign the approval as above. The sender's `send`
   command checks that proof against its own queue trust, persists intent
   and publishes one complete packet without replacement under
   `delivery/bus/verified-v1/requests/<uuid>.json`. A pending request exits
   with a failure status and reason `pending`. Repeating the command checks
   the local receipt, signed result and publication record in that order.
   Keep the same operation ID. Changes to policy or request content cannot
   redirect reconciliation. After confirmed publication the sender never
   recreates a lost packet. Before confirmation it can finish publication
   only with an identical packet and current authorization. Missing proof
   holds that operation. Once the stored approval or request window ends,
   check relay evidence for an earlier attempt. A late signed result can
   still settle the operation. Do not start another operation to recover it.
3. Initialize the marked relay and collect a fresh synthetic tick before
   copying packets into its `bus/verified-v1/requests`. Use the test's
   `local/queue.json` fixture for the account, master switch and recorded
   driver observation. The authenticated panel accepts only a UUID and
   revision for `test_send`. The same dispatch function checks the
   local signer and revocation files, 15-minute maximum approval window,
   original expiry, quiet hours, pause, allowlist, last successful heartbeat,
   and a unique focused observation no older than five seconds.
4. The relay persists a local in-flight marker before passing text to the
   fake driver's input stream. The panel reports `not_authorized` before
   that marker when a gate fails. The request can still run later. A
   recorded provider refusal is final. An interrupted attempt stays held. A
   matching observation records a simulated confirmation. Refusal and
   uncertainty have separate outcomes. Sign the exact local
   `verified-v1/<uuid>.result.json` bytes with the separate fixture relay
   key in namespace `achan-kakao-result`. Place the detached `.sig` beside
   that file. Run the queue test again to publish the signed result
   without another driver call. A published result can also be negative.
5. Copy the result packet back under `delivery/bus/verified-v1/results`.
   Repeat `send` to reconcile the UUID, fingerprint and relay signature.
   Only confirmed evidence yields `simulated`. Other outcomes include
   `rejected`, `held`, `invalid_result` and `mismatched_result`. A local
   verified receipt remains authoritative if the bus copy disappears.
   Replay verifies it against current local trust. Rotating or revoking
   the relay key can produce `invalid_result` for earlier receipts. Keep
   the original receipt and compare its UUID and fingerprint with the
   relay marker and signed outcome using the historical trust record.
   Do not restore revoked keys or repeat the send.

`achan settlement <file.json>` reads the same evidence without a retry. It
takes no workspace lock and writes nothing, not even temporary copies, so
it never stores the receipt that `send` would keep. OpenSSH reads
signatures through `/dev/fd`, so a system where it is missing (Windows) or
does not work reports `unavailable` for every plan for the verified queue. Exit 0 means only that
the query completed. It opens each record at most once, so all fields
describe the same bytes. If `prepare` and an approved `send` both finish
while the query runs, it can report `invalid` once; repeat it then. Read
these fields separately:

- `query`: `complete`, or on failure `invalid_input`,
  `invalid_configuration` or `unavailable`. A failed query says nothing
  about delivery and returns no other settlement field. A record that
  exists but cannot be read is `unavailable`. So is a link or a directory in
  its place, any record under a linked directory and, on Unix, a hard-linked
  file. A plan for the verified queue needs usable `queue_signers` and
  `queue_revoked` even while its result is missing, and a revocation list
  that OpenSSH cannot parse is `invalid_configuration`. So is a list that
  revokes both of achan's built-in diagnostic keys. If either trust file
  changes or disappears during the query, the answer is `unavailable`.
- `intent`: `stored` once an attempt is recorded, otherwise `missing`.
- `evidence`: `missing`, `valid`, `invalid`, `mismatched` or `unsigned`.
  Local simulations are `unsigned` because nothing independent signs them.
  Their records must still match the plan, or they are `invalid`. A result
  without its receipt stays `unsigned` until `send` repairs it.
- `outcome`: `confirmed`, `refused` or `uncertain` with valid evidence,
  otherwise null.

The legacy `outbox/pending` and `outbox/done` trees stay separate.
`legacy_evidence` reports only presence for reconciliation. It never
promotes an old request or treats an old done file as authenticated.
Preserve local markers, results and receipts together across restarts.

## Synthetic Kakao relay producer

Run `cargo test --locked --offline -p achan-relay-kakao -- --test-threads=2`
on Unix. The library is gated by tests or an opt-in feature. The CLI selects
only `fixture` for replay. Tests and the separate `live` feature also include
the [offline transcript converter](../docs/relay-takeover.md#offline-transcript-checks).
The Windows core job tests the portable reader independently.

The [relay fixtures](fixtures/relay/) include a single observation and a
finite, two-tick recording.
`driver.json` simulates a Swift Accessibility helper at protocol v1 with
a SHA-256 pin over the ASCII string `synthetic-swift-ax-helper-v1`.
Its signature and permission flags are synthetic. An observation expires
after five seconds and is consumed even on refusal. Tests reject mismatched
targets, lost focus, protected dialogs and attempts to enable sends.
No external helper, system scheduler, device or service runs.

The test creates an empty private directory containing `local/`, `bus/`
and a file named `.achan-relay` with the line `achan-relay-fixture/v1`.
It locks both directories and records the canonical location digest,
inode and creation time of the root and both directories in
`local/binding.json`. Device numbers are checked within a session.
The v2 binding survives a device number change between sessions. A v1
binding must match exactly before upgrade. A replacement, link, damaged
binding or unavailable creation time blocks the session. Use the original
directories on a filesystem that reports creation times. A second session
is busy. The presence of `local/incumbent.running` simulates an active
old relay. This check needs separate device validation before cutover.
Before writing to an empty bus the publisher pins the record digest
in `local/snapshot.sha256`. It can complete missing records of the same
snapshot on restart and refuses conflicting bytes. Only rooms, messages, file records
and heartbeat go on the bus. A separate local mirror provides `sample.txt`.

To reproduce `reference.json`, use the pinned Python sources above.
In a fresh temporary bus put the room from `snapshot.json` in the
`rooms` array of `rooms/rooms.json`. Copy only the independent envelope
`messages/alpha/2026-01-10/114000-2a53a97b.json` from the reader fixture.
Select the first registry entry in `io/kakao/kakao.json` at its frozen
clock and seven-day window. Use `load_rooms`, `select_surfaces`,
`iter_envelopes`, `build_index` and `append_cursor` as in the incumbent
collector. Two CPython 3.9.6 runs produced the same index and cursor
(UTF-8, two-space indent, final LF, SHA-256
`57f790af70802ea576b7b8d1d1bd459c7cd10d70adb63349377388799c892c46`).
The independent `dedupe.json` records the SHA-256 of the UTF-8 fields
room name, local HH:MM, sender and text joined by `|`, the original
sent time and no retries. A message whose sender or text has a `|` gets
another form: the SHA-256 of the byte 0xFF and then, for each of the same
four fields, its length in bytes as an unsigned 64-bit big-endian number and
its UTF-8 bytes.

### Replay recorded cycles

The CLI role requires macOS and the `relay` feature. Use a separate empty
fixture for this rehearsal. A single-snapshot pin cannot seed a cycle run.

```sh
cargo build --locked --offline -p achan-cli --features relay
copy=$(mktemp -d)
copy=$(cd "$copy" && pwd -P)
mkdir "$copy/local" "$copy/bus"
printf 'achan-relay-fixture/v1\n' > "$copy/.achan-relay"
cp tests/fixtures/relay/runtime.json "$copy/local/runtime.json"
target/debug/achan --workspace "$copy" relay kakao doctor --json
target/debug/achan --workspace "$copy" relay kakao once --json
target/debug/achan --workspace "$copy" relay kakao run --json
target/debug/achan --workspace "$copy" relay kakao status --json
```

`doctor` checks a recorded observation and `status` reads local progress.
Both leave the fixture unchanged. `once` requests one manual tick and
`run` consumes the remaining recorded ticks, then exits. Expect two cycles
and one message. Repeating `run` preserves the single published envelope.
`pause` and `resume` persist the scheduling setting. While paused, `run`
only publishes heartbeats. Explicit `once` still collects without resuming
or claiming a daily or interval slot. Scheduled retry delays neither block
manual attempts nor change when they succeed or fail. A pending manual
batch can be retried with `once`. Recover a pending scheduled batch with
`run` (after `resume` if paused) before manual collection. The lock
serializes controls and collection. Preflight and publication process
managed rooms from high to medium to low priority, in configuration
order within each priority. The heartbeat lists each failing room by
`slug` and consecutive `count` in `rooms_failing`. A clean read resets
only that room. Daily retries count once per Korean calendar day. In a
live relay they count once per daily run, also after midnight. In
interval mode each distinct tick counts once, including recovery retries.
A manual attempt changes only the counters for managed rooms with a
scan. Missing scans still block preflight. CLI health reports only the
number of failing rooms. If the
last preflight failed, another unpaused `run` reports the failure until
a fresh eligible observation succeeds. Use `status` to inspect progress.
Append later synthetic ticks to exercise more cycles. Send permission in
the room registry is preserved independently. The panel can rehearse a
verified queue request against a fake driver. Native input and live sending
remain unavailable.

The recording is bounded to 8 MiB, 32 rooms and 512 increasing Unix
millisecond ticks. A tick supplies a scan per managed room. Its optional
`checks_ms` readings advance the injected clock after observation and
before writes. After the final sample the clock holds steady. A stale
observation, reversed clock or failed preflight cannot consume a daily
claim. The schedule accepts `{"mode":"daily","at":"11:40"}` in Korean
local time or `{"mode":"interval","seconds":60}`. Preflight retries
back off from one minute to fifteen. Room, schedule or binding changes
require a separate fixture.

### Commit and recover a recorded cycle

Each scan uses the newest 100 rows. A complete 100-row scan reports
no gap, even without overlap. Display labels with narrow spaces and
mixed-case AM/PM retain the same ID. Repeated bubbles get occurrence
numbers within each day in the window. Expansion keeps the preview ID.
An exact later date can file that ID again in a separate directory.
While the hash is remembered, changing an estimated timestamp alone
does not create a second filing. After 200 other hashes evict it, a
later estimate above the high-water mark can file the same ID again at
a new destination. This deliberate exception favors a duplicate over
losing a message.

IDs of messages with a `|` in the sender or the text had the joined form
before. Two such messages could share one. A remembered old ID is therefore
compared with the files stored under it, with or without its date. When all
of them have another message, the ID is ignored and the message is filed
under its new ID. Without a readable file the old ID holds. A recorded retry
under an old ID is always tried, and its success puts both IDs in the
history. A file that already has the message keeps its old ID.

The checkpoint keeps 200 recent hashes per room, their filing dates,
high-water times and retry exceptions. A completed scan remembers IDs
suppressed below the mark. The legacy `local/dedupe.json` mirror keeps
its original format.

Under the session lock, the relay checks the observations and all
destinations it plans to publish to. A link, unreadable message or
conflicting identity at a publication destination stops the attempt
before it can leave a pending batch. The relay checks the envelope
schema and field types against the portable reader's requirements.
The private v2 checkpoint in `local/progress.json` contains message
bodies while a batch is pending. Keep it with the isolated fixture.
Use a fresh fixture for this version of the unreleased role.

The checkpoint pins the envelopes, relative destinations, gap flag
for each managed room and complete success state before publication.
The relay then writes the registry, immutable messages, dedupe mirror
and heartbeat. The final atomic checkpoint commits the success state.
Temporary files stay in their destination directories.

For recovery, keep the same tick, schedule and room bindings. Supply
fresh, valid observations and retry the interrupted action. The relay
rechecks the session, targets and clock before writing. It publishes
the saved batch even if rows have changed or disappeared. Removing a
clipped row cannot hide the original gap in `truncated_last_cycle`.
If a destination becomes obstructed after the checkpoint, preserve
the obstruction separately, restore the correct destination and retry.
If a previously filed message disappears while a batch is pending,
restore the original file at its destination and retry. The saved
observation cannot replace that first capture.
A paused schedule keeps sending heartbeats locally until resumed.

A readable envelope at the destination with matching full ID, room
name, slug and sent time is already filed. Its first bytes stay intact
and its hash returns to the ring. The cumulative `content_differences`
count in CLI health and status includes observations that differ from
the first record beyond `captured_at`, including altered text, expansion
and estimate changes. After eviction, a row below the high-water mark
is compared once against its own readable, matching envelope. Missing,
unreadable, linked or foreign files for these suppressed rows are skipped
without recording a difference or a filing date. New messages in the same
scan still publish. The saved plan includes the count, so retry does not
repeat the comparison. Rows still recognized by the 200-hash ring are
not compared. This count does not indicate which version is correct.
Message content stays out of diagnostics and the bus heartbeat keeps
its existing fields.

The relay stages and publishes files relative to the locked local and
bus directories. Tests replace a parent before staging and before
publication and check that no bytes reach the replacement directory.

The [cycle tests](../crates/achan-relay-kakao/tests/cycles.rs) use the
unchanged portable reader and cover lock contention, backoff, pause,
restart, expired observations and interrupted writes. On macOS also run
`cargo test --locked --offline -p achan-cli --features relay --test cli relay:: -- --test-threads=2`,
and once more with `--features live`. A build in which another package turns on
the feature of the library alone must still refuse a live root:
`cargo test --locked --offline -p achan-cli -p achan-relay-kakao --features achan-cli/relay,achan-relay-kakao/live --test cli relay:: -- --test-threads=2`.
The [live cycle tests](../crates/achan-relay-kakao/tests/live.rs) drive
whole cycles over three rooms with the fake helper in
`fixtures/relay/helper.sh`, synthetic transcripts and a clock that only the
test moves. They cover failures of one room and of the environment, stale and
foreign transcripts, and a restart after lost focus. One test runs the cycle
in a child process that is killed at each helper call. Another cuts the cycle
off, by unwinding, at each use of the clock, at each start of the helper and at
each read of a saved file after the first room was opened, including the reads
that check a write, but not those of the binding. No cut falls between the rename of a new file and the sync
of its directory. Both tests then run the next cycle
and compare the bus with an uninterrupted run. The daily tests end a run
blocked, cut off, missed or paused before midnight, and start again in the
night, days later and at the time of the next run. The loop tests drive the
commands of a live root turn by turn. They cover a clock that goes back or tells
no time, a long sleep, a pause, a second instance, an error that passes, one
that ends the loop, a batch that cannot be published for a while, a message file that
changes under a read, and a saved state that something else changed between two turns
or within a cycle. The commands that the `live` feature adds to the CLI use the system
clock. Their tests only cover what is refused before a helper starts,
never a cycle, and never `run`, which would not end.
Physical remounts, a real helper and the dedicated Mac still need
separate operational verification.

### File confirmation replay

A message row can name one attachment in `file_name`. Its immutable
envelope records the name and a null path. The optional `files` array
on that room's scan records the outcome of each synthetic operation.
For the two ticks in `runtime.json`, set the first row's `file_name` to
`sample.txt` in both scans. Use the first object in [file.json](fixtures/relay/file.json)
as the only entry in the first scan's `files`, then the second object in
the second scan. Run `once`, restart and inspect `status`. Expect
`pending_files: 1` and no manifest. Run the remaining tick with `run`.
Expect one `kakao-file/v1` entry in `bus/media/captured.jsonl`. Zero
pending files omits the count. The reader verifies its own separate
`intake/sample.txt` containing exactly the three bytes `abc`.

The optional runtime `file_limits` object has `max_files` and `max_bytes`
per room scan. Defaults are 8 files and 1 MiB, with ceilings of 32 and
4 MiB. The driver records UTF-8 fixture content only for a confirmed
result. The manifest carries metadata only. A full message ID, room,
timestamp and attachment must agree. Neither a name nor a path is
sufficient. A local claim in `local/file-claims.json` precedes Save.
Timeout, incomplete Save, uncertain outcome, lost focus or a protected
dialog stops further saves in that tick. Later ticks skip new saves in
the affected room until confirmation. Other rooms may continue. Registration
waits for all claims to clear. A later `confirm` must prove the same
identity, size and SHA-256. Never discard claims to retry.
Keep the recording, checkpoint, claims and bus together across restarts.

The local ledger distinguishes occurrences by room slug, full message
ID and `sent_at`. The public v1 manifest retains one row per occurrence
without adding a date. Its ordered bytes must match either the last
commit or the exact pending append. A restart can finish that append
without adding another row. When two days share an ID the portable
reader holds both records as ambiguous. The relay also records a later
estimate after eviction. The portable reader still keys messages by
day and ID and can refuse conflicting same-day envelopes.

### Local operator fixture

In the marked fixture above, before consuming the ticks, start the
panel explicitly on macOS. Use a fresh synthetic token only. For example,
from the repository root in a private terminal, run

```sh
(umask 077 && printf 'fixture-%s\n' "$(openssl rand -hex 16)" > "$copy/local/operator.token")
target/debug/achan --workspace "$copy" relay kakao panel 8765
```

Open `http://127.0.0.1:8765/` and enter the value from the local token
file. The panel holds the exclusive session until interrupted or after
128 connections. It never opens a browser or starts a background worker.
The page contains no room data. Every API operation requires the bearer
token. Requests use `POST /api` with JSON and a maximum body of 1024 bytes.
The service accepts only its loopback Host and rejects foreign origins.
If the port is in use, the command reports `port_busy` and stops. Start it
again with another port.

Refresh status, then scan the next tick. To rehearse registration,
include a second uniquely identified room with `managed: false` and a
matching recorded observation. Registration rechecks the selection.
Change a managed room's priority, pause, collect once, resume and replay
the schedule. Each action runs under the same lock as collection. Room
changes are held during publication recovery. Registration and priority
overrides persist in local progress. The original recording, unknown
settings, slugs and independent send permissions remain intact. The
next collection publishes the effective rooms. Stale revisions are
refused. Refresh after a lost reply before deciding on another action.

Run `bun test crates/achan-relay-kakao/tests/panel.test.js` for delayed
UI responses and the relay crate tests for loopback requests, conflicts
and interrupted file confirmation.

The [takeover rehearsal](../docs/relay-takeover.md) moves ownership from a fake
old relay and back, with interruptions at every step. `relay kakao preview`
checks a marked rehearsal without writing. `relay kakao export` turns a private copy
of the old relay's state into a checkpoint. Its tests build that copy from invented
files. No live stage is verified.

## Offline Kakao relay copy

The [Kakao bus fixture](fixtures/io/kakao/) is entirely synthetic. Run
`cargo test --locked --offline --workspace kakao -- --test-threads=2`.
For a manual replay, use a fresh copy with private, stable directories.
Keep the fixture's own `workspace.config.yaml` with `relay_root: bus`.

```sh
copy=$(mktemp -d)
cp -R tests/fixtures/io/kakao/. "$copy/"
printf 'achan-kakao/v1\n' > "$copy/.achan-kakao"
achan --workspace "$copy" io describe kakao --json
achan --workspace "$copy" doctor --provider kakao --json
achan --workspace "$copy" io kakao compare --json
achan --workspace "$copy" io kakao collect --json
```

The marker opts in only this copy. Replay uses the frozen clock and
room registry in `kakao.json`. Collection requires an enabled Kakao
provider, a nonempty `relay_root` and the `message.scan` capability.
It always reads the local `bus/` directory. The configured path cannot
redirect it to a live relay.

Both `io describe kakao` and `doctor --provider kakao` report
`replay.state` and `replay.runnable` for local collection. For this fixture
`replay.runnable` is true and the doctor exits 0. Live operation fields
`authorized` and `runnable` remain false.
The doctor's `relay` field reports heartbeat age, collection age, schedule,
pause, driver readiness, failed rooms, truncation and registry counts separately.
A heartbeat older than three one-minute intervals is stale. A live relay
that was paused before its first read publishes `heartbeat_at: null` and is
reported as `never`. A missing status is not. If only the relay read fails, the doctor keeps the provider details. Kakao refusals put
the machine code in `error` and guidance in `advice`.

The read-only `io kakao compare` checks the bus against the independent
`kakao.reference.json` and reports zero additions. Each scan selects
enabled registry entries with a unique managed room match. The index
contains only the current scan. Collection distinguishes messages by
directory date, room slug and full message ID, preserving the original
ID in the index. The first `io kakao collect` adds four messages and an
unchanged replay adds zero. Collection takes the workspace lock, checks
for conflicting evidence and publishes `inbox/auto/kakao/_index.json`
before the private `inbox/_state/kakao.json` checkpoint. It stores the collection
cursor, full evidence, day directories, room bindings and incomplete count.
Conflict evidence survives partial reads until its source day leaves the
scan window, even for messages with no sent time. Legacy entries without
directory dates use the last scan day until refreshed or expired.

The next `io kakao collect` resumes from `inbox/_state/kakao.json` and
rejects a replay time earlier than the private `cursor.last_run_at`.
`kakao.reference.json` captures the incumbent's `sync-cursor/v1` row for
comparison. Replay leaves `inbox/_state/sync-cursors.jsonl` unchanged, so
`achan status` counts no new cursor and downstream digest readers see no
new ledger row. The [#48 rehearsal](https://github.com/STAIxBWLB/agent-channels/issues/48)
allows at most one writer per source during the synthetic handover. This
build does not transfer ownership.

Collection rejects output paths that overlap a configured queue, drop or
cursor before acquiring the lock. The bus and downstream cursors stay
unchanged. Keep the copy private. Each file, the message batch and the
checkpoint are bounded at 8 MiB each. A `checkpoint_limit` refusal occurs
before either the index or cursor is replaced.

### Independent recording

The reference uses the same pinned Python sources and runtime as the
recorded-page comparison above. Two fresh temporary roots reproduced
SHA-256 `3d77755f5f8308ad20798aea13d3c4162f731ce6aa60c19bfe4c8fe0357681e5`.
Use the included bus directly, supply the registry from `kakao.json`,
freeze both modules at `2026-01-10T12:00:00+09:00` and collect seven days.
The two selected rooms yield four distinct messages, including two at the
same minute with the same text. The legacy row omits attachments and
estimated time. The preview retains the full opaque ID and both flags
in the private evidence. The public index keeps the legacy schema.
The status and envelope shapes follow relay source revision
`eb290d2b8dfe93c7199a95bb03b02b22c5124bb6`.

### Captures and explicit intake

`io kakao collect` reports eligible message handles. `io kakao exports`
lists manual text files by content digest. Pass one handle to
`io kakao stage` to publish a pending item and receipt. Manual exports
preserve all bytes and rows. A message bundle contains the envelope
and at most one verified file. Staging either type requires the same
offline replay permission as collection (enabled Kakao with a relay
root and declared `message.scan`). Listing export handles is read-only.
Staging checks permission before creating a lock, then rechecks it and
the selected bytes under the import lock. The writer keeps the primary
payload in memory until it stages files under `inbox/_state` and honors
terminal manifests.

The capture reader rescans complete manifest lines, counts malformed
rows and waits for a newline on the tail. Inferred, ambiguous and
unmatched captures stay unlinked. The reader ignores `saved_path`.
Only a matching room, message ID, unique filename, size and SHA-256
can select bytes under `intake/`. The fixture adds a synthetic
`sha256` field. For a legacy capture without it, the operator can
supply `intake/verified.json`, a map from the message handle to a
lowercase hex SHA-256. A conflicting or missing digest keeps the file
on hold. The handle hashes the compact JSON array of provider, fixture
scope, room slug, directory date (YYYY-MM-DD) and full message ID.
A capture has no directory date. If two days share the same room and
ID, even a single matching filename cannot disambiguate the capture.
In-window evidence keeps the hold through temporary sync gaps.

### File limits and staging recovery

Each capture or export scan allows 8 MiB per file and 32 MiB in total.
If a file exceeds either limit, the scan holds only that candidate.
Other eligible files can still yield handles.
`captures.oversized` and `captures.over_budget` are already included in
`captures.unmatched`. Do not add them again. `io kakao exports` counts
skipped exports in `exports_held`. Text output shows nonzero hold counts.

`io kakao collect --json` lists one entry per unmatched row in
`captures.unlinked`, in manifest order, up to 100 entries.
`captures.unlinked_truncated` is `true` above 100 unmatched rows and
`false` otherwise. `captures.unmatched` counts them all. Ambiguous, inferred and
malformed rows contribute only to their own counts.

`line` is the 1-based line in `bus/media/captured.jsonl`, including
malformed lines. The message `handle` is absent only for `no_message_id`
and `message_not_found`. The first failed check determines `reason`.

| `reason` in check order | Meaning |
| --- | --- |
| `no_message_id` | Missing or blank message ID |
| `message_not_found` | No scanned or retained message matches the room and ID |
| `message_not_in_scan` | Only a retained message matches |
| `name_not_accepted` | File name fails the replay rules |
| `no_file_attachment` | No attachment of type `file` |
| `name_mismatch` | Attachment name differs from the row |
| `no_digest` | Neither the row nor `verified.json` supplies a digest |
| `no_size` | Row lacks a file size |
| `digest_conflict` | Row and `verified.json` digests disagree |
| `file_missing` | File missing from `intake/` |
| `oversized` | Declared or actual size exceeds 8 MiB |
| `over_budget` | File exceeds the remaining scan budget |
| `size_mismatch` | File size differs from the row |
| `digest_mismatch` | File digest differs from the expected digest |

If staging cannot find an export digest and any export was held, it returns
`export_scan_incomplete`. The scan cannot tell whether a held file matches.
A miss with no holds returns `unavailable`. Run `io kakao exports` and
select a handle shown in the listing. For either limit, make a smaller
isolated copy containing only eligible files and repeat the listing.
Keep the original files, digests and checkpoint intact. If the digest
was present before locking and disappears at recheck, staging reports
`source_changed` even if another file was held. Verify the source again
before retrying.

Run `io kakao collect` after `collection_required` to record the message
and its verified link. This also applies when a room previously identified
by slug gains a native `chat_id`. A changed message row or a replacement
of an existing native room ID remains a `conflict`. Reconcile the original
evidence before staging. Never overwrite a manifest, receipt or cursor
to clear a refusal.

If the source changed, wait for stable bytes. After restoring a verified
file, check that its handle is available again and retry `io kakao stage`
explicitly. Staging never retries automatically.

The [CLI controls](cli/kakao.rs) vary the declared and actual capture
sizes independently, with one or both one byte over 8 MiB. The affected
link stays on hold, its previous digest survives and another message can
still be staged. Restoring the original file and collecting again makes
its verified bytes available for staging. A skipped export leaves the
remaining scan budget available for a later file that fits exactly. The
lock tests change a message or export between selection and import and
check that no item or receipt appears. An oversized recording, envelope
or reference still stops the scan before publication.
