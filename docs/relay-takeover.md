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
| 3. Collection cutover | **Unverified** | Relay operator | Preview without blockers. Old relay unloaded, stopped and not returning. Final checkpoint pinned. New relay started paused, with sending off, before an approved collection | A blocker, a second writer, a changed checkpoint, a lost or repeated record, or sending on | Run the rollback below |
| 4. Outbound validation | **Unverified** | Delivery approver | A separate approval and a controlled test of the verified queue: one attempt, one signed result, one receipt | An uncertain result, a second attempt or a request outside the approved scope | Turn sending off, keep the evidence and reconcile by hand. Never resend |
| 5. Retirement | **Unverified** | System owner | Written acceptance after an agreed period with stages 3 and 4 verified, and a tested rollback | Any open hold, uncertain send or unverified stage | Keep the old relay, its definition and its checkpoint restorable |

Each stage needs its own approval. Finishing one does not start the next.

## Takeover sequence

1. Preview. Continue only with no blockers.
2. Force sending off in the old relay's local setting.
3. Unload and stop the old relay. Check that it is not loaded, running or driving
   the device.
4. Move pending v1 requests to the hold.
5. Preview again, then pin the old relay's final checkpoint.
6. Import it as paused state. Refuse a damaged, incompatible or changed checkpoint.
7. Start the new relay paused, then check health and controls.
8. Collect only after a separate approval.

## Rollback sequence

1. Force sending off, then pause, unload and stop the new relay. Check that both
   relays are quiet.
2. Take the relay's own locks, so no collection or send is still in flight. If they
   are busy, stop here with both relays stopped, and repeat later.
3. Move pending v1 requests to the hold.
4. Translate the new state onto the pinned checkpoint. Keep unknown fields, old send
   markers and file claims.
5. If translation is not exact, stop here in `held`.
6. Check that the old checkpoint is present, compatible and not older than the export.
7. Check with both stopped that sending is off. Start the old relay.
8. Check both the setting and the running relay. If either allows sending, stop it,
   force sending off and stay in `held`.
9. Move requests that arrived during the restart to the hold.

An interrupted takeover can be repeated or rolled back. An interrupted rollback can
be repeated. If the new relay never collected, the old relay gets its own pause
setting back. Otherwise it gets the newest one.

### Leaving a hold

| Reason | Reconcile |
| --- | --- |
| `unfinished_publication` | The new relay pinned a batch it did not finish. Decide who completes it before changing owner |
| `room_changes` | Rooms were registered or changed in the new relay. Apply them to the old configuration by hand |
| `checkpoint_changed` | The old checkpoint changed after it was pinned. Find the writer and restore the pinned bytes |
| `older_forward_state` | The new state is behind the pinned checkpoint. Find the newer state |
| `forward_state` | The new state is missing, damaged or older than the last recorded collection. Restore the newest `progress.json` and `file-claims.json` with their bus |
| `older_checkpoint` | The old checkpoint is behind the last export. Restore the exported one |
| `incompatible_protocol`, `room_mapping`, `relay_config` | The checkpoint and the relay settings no longer match. Restore the ones used for the takeover |
| `sending_on` | Sending was on right after the restart. Find the writer of the setting and block it first |
| `file_evidence`, `checkpoint` | Evidence is damaged or missing. Restore verified files together with their bus |

The preview keeps showing the reason until then. Run the rollback again after
reconciling. There is no override.

## Preview blockers

`dual_ownership`, `respawn`, `untrusted_program`, `service_definitions`,
`send_setting`, `send_evidence`, `relay_config`, `relay_marker`, `relay_binding`,
`relay_state_present`, `unfinished_rollback`,
`checkpoint`, `incompatible_protocol`, `room_mapping` and `file_evidence`. After a
hold, the reasons above are listed too. The output has only the phase, counts, compatibility and these names.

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

- The old relay's checkpoint is a synthetic format, `achan-relay-checkpoint/v1`. A
  real export must be mapped to it and compared before stage 3.
- The fake manager models loading, respawn, a busy driver and startup settings. It
  does not show how a real service manager behaves.
- Between the last check and the old relay's start, another program could turn
  sending on. The check after startup finds that and stops the relay, but cannot
  undo a send made in between. Moving requests to the hold first keeps that window
  small. A live plan must also block writes to the setting.
- The journal records the new relay's state after the import and after each rehearsed
  collection. If an older valid state is put back after a run made any other way, or
  after a crash before that record, the rollback cannot tell. A live plan must record
  the state after every run.
- The package check sees programs found through `PATH`. It cannot see a call to an
  absolute path.
- A synced folder cannot decide which of two machines owns the device. The rehearsal
  covers one machine.
