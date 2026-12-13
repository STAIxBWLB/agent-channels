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

## Writer coordination

Run imports only in an isolated workspace. Every writer must hold the same
exclusive lock at `inbox.paths.state/achan.lock` throughout the read and publish
sequence. The importer replaces the receipt log atomically. An independent
append that bypasses the lock can be lost. Keep the incumbent as the only
writer in the live workspace during comparison.

After a process crash, replay the original drop. The importer recognizes
published items and restores a missing receipt. Unpublished temporary copies
can remain in private state storage. Keep those copies private.
