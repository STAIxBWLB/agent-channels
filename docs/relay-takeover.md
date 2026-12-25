# Relay takeover and rollback runbook

Status: rehearsed offline on synthetic data only. **Every live stage below is
unverified.** Nothing here authorizes a live step. A missing live result stays
unverified and is never inferred from an offline result.

The rehearsal is a library with a fake service manager. It starts no process and
cannot reach a real service manager. The only command is the read-only preview.
A manager for a real machine does not exist and needs its own approval.

## Rules at every stage

1. One writer owns the device, cursor and bus. Stop and unload one relay, and check
   that it does not come back, before starting the other.
2. Sending is off from the first step of a takeover, and is forced off again before
   any restart of the old relay, whatever a snapshot says.
3. Unresolved v1 requests move to a hold outside every runnable queue. None is
   resent, approved or converted.
4. New state is never replaced by an older snapshot. State without an exact old form
   stays held, with both relays stopped and sending off.
5. Record counts, digests and outcomes only. Leave out names, accounts, hosts and
   message content.

## Stages

Owners are roles. Assign a person to each before starting, and record it privately.

| Stage | Status | Owner | Evidence needed | Stop condition | Recovery |
| --- | --- | --- | --- | --- | --- |
| 0. Offline rehearsal | Covered by the tests below | Implementer | Rehearsal, preview and package checks pass on the reviewed commit | Any failure | Fix and repeat. No live effect is possible |
| 1. Device validation | **Unverified** | Device operator | Signed program and helper identity, version, permissions and local management access. Existing readers accept the bus format | Any mismatch, missing permission or need for a permission change | Leave the old relay in service. Remove only what this stage added |
| 2. Opt-in reads | **Unverified** | Provider account owner | One approved read per provider and account into an isolated copy, compared with the incumbent. The incumbent cursor is unchanged | Wrong account, cursor movement, any write or an unexplained difference | Turn the binding off and discard the copy. The incumbent continues |
| 3. Collection cutover | **Unverified** | Relay operator | #96 settled. Preview without blockers. Old relay unloaded, stopped and not returning. Final checkpoint pinned. New relay started paused, with sending off, before an approved collection | A blocker, a second writer, a changed checkpoint, a lost or repeated record, or sending on | Run the rollback below |
| 4. Outbound validation | **Unverified** | Delivery approver | A separate approval and a controlled test of the verified queue: one attempt, one signed result, one receipt | An uncertain result, a second attempt or a request outside the approved scope | Turn sending off, keep the evidence and reconcile by hand. Never resend |
| 5. Retirement | **Unverified** | System owner | Written acceptance after an agreed period with stages 3 and 4 verified, and a tested rollback | Any open hold, uncertain send or unverified stage | Keep the old relay, its definition and its checkpoint restorable |

Each stage needs its own approval. Finishing one does not start the next.

## The ownership gate

One gate decides every change of owner, for takeover, collection and rollback. Its
record holds the newest evidence seen so far: tick, cycle, known messages and the
newest message time per room, every Save and v1 send with its state, and digests of
the rest. The record lives across rounds, only rises and is never cleared. A saved
journal without it is refused.

- No owner starts or collects on evidence behind the record. This comes before every
  other rule. Equal counters with different evidence cannot be ordered, so they hold.
- A higher cycle does not excuse lost work. A Save must stay listed, and a confirmed one
  may not open again. Otherwise the copy counts as behind the record.
- Remembered messages and retries are two lists of at most 200, newest first. An entry
  may leave only by the rule of its own list: the oldest ones when that list was full,
  and a retry also after its success. A full list says nothing about the other one. If
  the remembered list turned over completely, a missing retry proves nothing. Entries
  that left a full list may also come back in another order, because they can fail again.
  A list that is too long or names a message twice is damaged evidence.
- While a batch stays pinned at the same cycle, the batch and the message state must stay
  equal. The file ledger may change only to a state that runs of this batch can write
  from the recorded one, also when they were interrupted. The gate walks the same steps
  as the relay to decide that. Anything else holds as `forward_state`. The manifest must
  fit the ledger, apart from one row that the ledger has announced. Otherwise it holds
  as `file_evidence`, and so does a ledger that lists one Save as both open and confirmed.
  The hash of an announced row that is not in the manifest yet is not checked. The next
  run drops that announcement.
- The same holds for every v1 send in the old checkpoint, whichever relay owns the bus.
  A matching completion file counts as done and is remembered. A send that is lost or
  open again blocks as `send_evidence`.
- Sending has two switches: the old relay's setting and the new relay's verified queue
  (`local/queue.json`). Both are forced off, and either one blocks as `sending_on`.
- A pause or a heartbeat is not evidence. The gate marks its own pause in the new
  relay's state. An ordinary pause or resume removes that marker, so the last one the
  operator chose is known at every step. Without the marker the state is written as
  before. Releases up to 0.1.2 refuse state that holds it.
- An in-flight attempt of the verified queue is recorded with its fingerprint. Its
  marker may leave only after a matching result was seen.
- One list of conditions decides whether a relay may start or collect: both services
  (ownership, respawn, program), sending, send evidence, relay settings, marker and
  binding. It is checked before a start, again after it, and before a collection. A
  relay that ends up beside a blocker is stopped and held with that reason.
- The next owner's own copy is compared with the record again right before its start.
- An accepted copy raises the record before anything stops. A refused copy never
  changes it.
- An error at that point that can be repeated (contention, storage or a service call)
  is returned, and nothing was stopped. At most new proof was written.
  A takeover does so for every error.
  A rollback carries any other error, such as a link in place of the relay's state,
  past the stop. It is returned once both relays are stopped with sending off.
- A completion or an attempt that the gate saw right before or after a start is recorded
  before the command reports success, and may not be gone again.
- Each check takes one reading of the old checkpoint, the completion files, the
  attempts, the relay's settings, state and ledger, and the bus manifest and status. It
  reads each of these files once, and decides, counts and records with that reading
  alone. A damaged file marks the reading and does not hide the others. A marker without
  a valid request id and fingerprint is damage. It is never recorded.
- Attempts, and matching completion files of recorded sends, are proof whatever the
  checkpoint says. A command saves new proof before anything can refuse the copies. A
  first takeover has no journal yet. Its own preview gives it the first record.
- The directories of the relay are opened once per command. Settings, state and evidence
  are read only through them. The path is compared with them, and a directory that was
  exchanged is refused.
- The checkpoint's own send ids and statuses are recorded only when the same reading was
  accepted. A refused checkpoint, or one that was not compared, adds nothing, so the
  right one can still replace it. A checkpoint beside damaged or lost sends is refused.
- Every completion file of a known send must match it, even if the send is already done.
  A send that is done needs no file.
- Send evidence that was damaged or lost before the stop ends in a hold, even if it
  looks right after the stop. The decision is saved before the first stop and survives
  an interruption. Only a new rollback from `held` judges the evidence again.
- Every retry passes the gate again. If the new relay moved on after an export, it
  is exported again.
- After any attempt to start a relay, every error records a hold, stops both and forces
  sending off. The first error is reported, even if the cleanup fails too.

## Takeover sequence

1. Preview. Continue only with no blockers. Record the accepted evidence.
2. Unload and stop both relays, then force sending off, even if a stop fails. Check
   that neither relay is loaded, running or driving the device.
3. Take the new relay's own locks, so none of its writers is still in flight.
4. Move pending v1 requests to the hold.
5. Compare both copies with the record, because the old relay may have worked since
   the preview. Evidence that does not fit ends in `held`.
6. Import the old checkpoint as paused state. If the new relay's kept state is newer
   and the checkpoint has not moved, continue on that state instead.
7. Start the new relay paused, then check sending, both services and the evidence
   again.
8. Collect only after a separate approval. A collection on evidence behind the
   record, or by a running relay that can send, stops both relays and holds. So does
   a run that leaves older or damaged state or ends beside a blocker, and a finished
   batch whose manifest does not match the file claims or is no plain file of a normal
   size (`file_evidence`). A failed read that can be repeated is returned as an error.

## Rollback sequence

1. Record the newest accepted evidence. After an error that can be repeated, return it
   and leave both relays as they are. Otherwise stop and unload both relays, force
   sending off and take the relay's own locks, as above.
2. Move pending v1 requests to the hold.
3. Compare both copies with the record. If the new relay moved on, translate its
   state onto the old checkpoint. Keep unknown fields, old send markers and file
   claims. If translation is not exact, stop here in `held`.
4. Check with both stopped that sending is off. Start the old relay.
5. Check the setting, the running relay and its checkpoint. If sending is allowed or
   the evidence is behind the record, stop it and stay in `held`.
6. Move requests that arrived during the restart to the hold.

An interrupted takeover can be repeated or rolled back. An interrupted rollback can
be repeated. A busy lock or a storage error after the stop and before a start is not a
hold: both relays stay stopped with sending off, and the same command can be repeated.
An unreadable relay marker is such an error. Only a missing or wrong one is
`relay_marker`.

The old relay gets the last pause or resume that the operator chose, also after a hold.
The new relay's choice is read under its own locks and saved before the gate sets its own
pause. If the old checkpoint changed since the last agreement, its own setting is the
newest choice. A collection resumes the new relay, which counts as a resume. If the new
relay's state cannot be read, the rollback returns the error. If it is damaged, the
rollback holds.

A rollback that met both a hold and an error that cannot be repeated ends in `held` and
still returns that error.

### Leaving a hold

| Reason | Reconcile |
| --- | --- |
| `forward_state` | The new state is missing, damaged or behind the record. Restore the newest `progress.json` and `file-claims.json` with their bus |
| `older_checkpoint` | The old checkpoint is behind the record. Restore the newest one |
| `checkpoint_changed` | Both copies moved on since they last agreed. Find the second writer and restore the last agreed checkpoint |
| `unfinished_publication` | The new relay pinned a batch it did not finish. Decide who completes it before changing owner |
| `room_changes` | Rooms were registered or changed in the new relay. Apply them to the old configuration by hand |
| `incompatible_protocol`, `room_mapping`, `relay_config` | The checkpoint and the relay settings no longer match. Restore the ones used for the takeover |
| `file_evidence`, `checkpoint` | Evidence is damaged or missing. Restore verified files together with their bus |
| `send_evidence` | A completion does not match its request, or the marker or result of a verified attempt is gone or changed. Check by hand whether it was sent, then restore the right file |
| `dual_ownership`, `respawn`, `untrusted_program`, `service_definitions` | A service changed around a start. Restore its definition and program |
| `send_setting` | The setting is missing or unreadable. Restore it with sending off |
| `relay_marker`, `relay_binding`, `relay_state_present` | The relay directory is not the one that was taken over, or holds unknown state. Restore it |
| `sending_on` | Sending was on right after a start or before a collection. Find the writer of the setting and block it first |
| `start_failed` | A start, or a check after it, failed. Check both services and the setting |

The preview keeps showing the reason until then. Run the rollback again after
reconciling. It is the only way out of a hold, and there is no override.

## Preview blockers

Without `--workspace` the preview reads the physical current directory. Any other
relative path is refused as `non_canonical`, and the error asks for an absolute path.

`dual_ownership`, `respawn`, `untrusted_program`, `service_definitions`,
`send_setting`, `send_evidence`, `relay_config`, `relay_marker`, `relay_binding`,
`relay_state_present`, `unfinished_rollback` and the evidence reasons above. After a
hold, its saved reason is listed too. The output has only the phase, counts,
compatibility and these names.

Unknown top-level and room fields are kept. An unknown field inside claims, counts,
dedupe or file evidence is refused, because it could change their meaning.

## Offline checks

```sh
cargo test --locked --offline -p achan-relay-kakao rollback -- --test-threads=2
cargo test --locked --offline -p achan-cli --test cli rollback:: -- --test-threads=2
# macOS only
cargo test --locked --offline -p achan-cli --features relay --test cli rollback:: -- --test-threads=2
```

`scripts/check-inert.sh <achan>` runs default commands of a built or packaged
program in a synthetic root, with decoys for service managers and provider tools.
It fails if a decoy starts, if the root changes or if the relay role is present.
The release smoke test runs it on the packaged bytes.

## Limits of the rehearsal

- The gate covers interruption at any step, retries, restored older copies, work by the
  other relay, a sender left on, a replaced pinned batch and an exchanged relay
  directory. It does not cover an invented history that follows every rule, such as a full
  list of unknown messages under a newer cycle.
- After a full list turned over, an old message that is seen again can look like the rest
  of the record. A retry that is missing then holds, although it may have succeeded.
- One reading opens its files one after another. Before the relays are stopped, another
  program can change a file between two of them. The check after the stop runs under the
  relay's locks.
- The old relay's checkpoint is a synthetic format, `achan-relay-checkpoint/v1`. A
  real export must be mapped to it and compared before stage 3.
- The fake manager models loading, respawn, a busy driver and startup settings. It
  does not show how a real service manager behaves.
- Between the last check and the old relay's start, another program could turn
  sending on. The check after startup finds that and stops the relay, but cannot
  undo a send made in between. Moving requests to the hold first keeps that window
  small. A live plan must also block writes to the setting.
- The record knows what the gate has seen. If a relay runs outside the rehearsal and
  its state is then replaced by an older copy that is still at the record, the gate
  cannot tell. After a rehearsed collection that was interrupted, the finish time
  published on the bus reveals such a loss. A live plan must record every run.
- The package check sees programs found through `PATH`. It cannot see a call to an
  absolute path.
- A synced folder cannot decide which of two machines owns the device. The rehearsal
  covers one machine.
