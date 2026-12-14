# C1 ledger comparison

Use synthetic data only in this repository and CI. Run the offline tests with
`cargo test --locked --offline --workspace -- --test-threads=2` after dependencies
are available.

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
