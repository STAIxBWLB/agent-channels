# Sharing the filing lock

Every program that changes inbox items or receipt rows must use the same
exclusive lock. This includes imports, corrections and retries. A program
that cannot take the lock must leave the workspace alone.

## Find the files

Read `workspace.config.yaml`. Resolve `inbox.paths.state` under `inbox.root`
(default state directory `_state`). The lock is always `achan.lock` in that
directory. The ledger is `inbox.paths.receipts` relative to `inbox.root`,
or `index.jsonl` in the state directory if omitted. A custom ledger path
does not move the lock.

For example, with `inbox.root: inbox` and the defaults, the paths from the
workspace root are `inbox/_state/achan.lock` and `inbox/_state/index.jsonl`.

## One write transaction

1. Create the state directory if needed. Open the lock file for reading and
   writing, creating it if missing, without truncating it. Use a regular file
   and reject symbolic links. Never rename, remove or replace this file.
2. Take an exclusive lock on that handle **before the first read of an item
   or the ledger**. If busy, wait or stop without changing any item or row.
   On retry, start again under the lock. File existence says nothing about
   ownership. If locking fails, stop.
3. Open the ledger by name only after acquiring the lock. Read the current
   item and rows again for every transaction. achan replaces the ledger by
   rename, so a handle opened earlier may still point to the old file.
4. Hold the same lock through the last write, including copies, moves, ledger
   publication and journal cleanup. Flush, sync and close the data files
   before unlocking. Release the lock and close the handle on every exit.
   Release the lock before waiting for another writer to finish.

## Compatible primitives

achan uses Rust [`File::lock`](https://doc.rust-lang.org/std/fs/struct.File.html#method.lock).
These are the [Rust 1.93 primitives](https://github.com/rust-lang/rust/blob/1.93.0/library/std/src/fs.rs#L768-L774).

- **Unix, including Linux and macOS**. Use `flock(fd, LOCK_EX)` on the whole
  file and `flock(fd, LOCK_UN)` to release it. Python exposes these through
  `fcntl.flock`. POSIX record locks such as `lockf` can be independent of
  `flock`.
- **Windows**. Use `LockFileEx` with `LOCKFILE_EXCLUSIVE_LOCK`, offset zero
  and both length words set to `0xffffffff`. Wait for acquisition to finish.
  Use `UnlockFileEx` with the same range. See the
  [Windows implementation](https://github.com/rust-lang/rust/blob/1.93.0/library/std/src/sys/fs/windows.rs#L354-L395).

## A conflict during publication

After syncing the proposed ledger, achan reads the current bytes again
immediately before replacing it. A missing ledger counts as empty. A change
causes a conflict and leaves the current ledger in place. Other read errors
also stop publication. A writer can still change the ledger between this
check and the rename, so every writer must take the lock.

Stop the competing writer and check the ledger. Keep the journal, moved item
and published copies. If the approved plan still matches, retry `item apply`
with the same fingerprint. For an interrupted intake, repeat the same import.

The [Python partner test](../tests/filing_lock.py) exercises this protocol on
Unix. After building the debug CLI, run `python3 -IB tests/filing_lock.py`
from the repository root. It creates its own temporary synthetic workspace.
