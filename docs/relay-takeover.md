# Relay takeover and rollback runbook

Status: rehearsed offline on synthetic data only. **Every live stage below is
unverified.** Nothing here authorizes a live step. A missing live result stays
unverified and is never inferred from an offline result.

The rehearsal is a library with a fake service manager. The preview is read-only, and
the export reads a private copy and creates one new checkpoint file. Neither can reach
a service.

`takeover`, `collect` and `rollback` can. They need the service tool's path and a
binding of the two services, and have a default for neither. Without `--apply` they
only show the plan. They were tested with a fake tool and never against a real service.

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

### Commands of each stage

The commands below are for the operator, with the approval of that stage. None was run
on a real service. `<...>` marks a private value that is recorded outside this repository.
In these commands `$dir` is the absolute path of the
[takeover directory](#the-takeover-directory), `$copy` that of a marked copy for reads and
`$state` that of the private copy of the old relay's files. `$old` and `$new` are the
service names of the two relays.

```sh
# Both services, for the plan and for the change
set -- --binding "<binding.json>" --tool /bin/launchctl
```

| Stage | Commands | Evidence to record | Stop if |
| --- | --- | --- | --- |
| 1 | `codesign --verify --strict <file>` for each program and helper, `shasum -a 256 <file>` for all six bound files, `/bin/launchctl print "gui/$(id -u)/$old"` and `/bin/launchctl print "gui/$(id -u)/$new"` | Exit codes and digests. The old relay is loaded (exit 0) and the new one is not (exit 113) | A code or digest differs, or a permission would have to change |
| 2 | One read for each source, then one collection for each channel, as [below](#stage-2) | Counts and the comparison with the old tool. The old tool's cursors before and after | The account is wrong, or anything outside `$copy` changed, the old tool's cursors included |
| 3, before | In a [takeover directory](#the-takeover-directory) without `legacy/checkpoint.json`: `achan relay kakao export --copy "$state" --rooms "$dir/relay/local/runtime.json" --out "$dir/legacy/checkpoint.json"`. Only after its exit code 0: `achan --workspace "$dir" relay kakao takeover "$@"` | The export's counts, the plan, `phase: legacy` and no blockers | `legacy/checkpoint.json` is already there (`conflict`), or the export ends with any other error or blocker: do not run the second command. Then any blocker, or a call in the plan that names anything but the two services |
| 3, change | `achan --workspace "$dir" relay kakao takeover "$@" --apply` | `phase: active`, exit code 0. The old service prints 113 | Any other phase or code. Go to the rollback |
| 3, collect | `achan --workspace "$dir" relay kakao collect "$@" --apply` | Counts, and one record for each new message | A lost or repeated record, or an error. Go to the rollback |
| 3, rollback | `achan --workspace "$dir" relay kakao rollback "$@"`, then the same with `--apply` | `phase: rolled_back`, exit code 0. The new service prints 113 | `phase: held`. See [Leaving a hold](#leaving-a-hold) |
| 4 | None. No command of this build sends through a live relay | | Always, until such a command exists and has its own approval |
| 5 | None. A takeover already disabled the old service. Keep its files | Written acceptance | Any stage above is unverified |

### Stage 1

The live reader has a [device checklist](relay-device-checklist.md) of its own, with the
approvals that it needs. It was written but never run, so this stage stays unverified.

### Stage 2

`$copy` is a separate directory with the marker `.achan-read`, its own configuration and
its own `operator/transports.json`. See [Opt-in transports](io-transports.md). Each
command can contact a live account, so each needs the approval of this stage.

```sh
achan --workspace "$copy" io read "<provider>" "<operation>" --source "<source>" --bound --json
achan --workspace "$copy" collect "<channel>" --bound --json
```

`io read` reads the one named source. `collect` reads every managed source of the channel.
Run `io read` for each of them first, and `collect` once per channel, only when all of its
managed sources are approved for this stage.

| | Expected inside `$copy` | Never |
| --- | --- | --- |
| `io read` | A private artifact and its handle | A moved cursor in `$copy` |
| `collect` | Artifacts, and the cursor of each source that was read completely, also if another one failed (exit code 1) | A moved cursor of a source whose read failed |
| Both | | Any change to the files or cursors of the old tool, or to the account |

### Stage 3

**Stage 3 cannot begin with this build**, for three reasons that no command above removes:

- No released build has a command that reads the real app. Its commands only replay
  recordings. A build with the `live` feature [reads a live root](#a-live-root), but no
  helper that it could read with exists yet.
- The gate turns sending off in `legacy/config.json` of the takeover directory. The old
  relay reads its own settings file. Until both are the same file, the gate has no proof
  that the old relay's sending is off.
- A rollback writes the checkpoint of the takeover directory, not the old relay's own files.

#### The takeover directory

`$dir` is absolute and free of links. Before the first command of the stage it holds
exactly this:

| Path in `$dir` | Content |
| --- | --- |
| `.achan-rehearsal` | One line, `achan-rehearsal/v1`, with its line break |
| `legacy/config.json` | `{"send_enabled":true}` or `{"send_enabled":false}`, as the old relay is set now. A takeover turns it off |
| `legacy/held/`, `programs/`, `relay/bus/` | Empty directories |
| `relay/.achan-relay` | One line, `achan-relay-fixture/v1`, with its line break. A live root has `achan-relay-live/v1` instead |
| `relay/local/runtime.json` | The new relay's whole `achan-relay-runtime/v1` file: `rooms`, `schedule` and `ticks`, 1 to 512 recorded ticks. `achan-relay-runtime/v2` has either `ticks` or a `live` object, which is empty or names the pinned `helper` with its `path`, `sha256`, `version` and `requirement`. With both or neither the export ends with `recording` |

The marker and the settings name the same kind of root: a fixture has `ticks`, a live root
has `live`. Otherwise the takeover is refused with `relay_marker`. If the two differ later,
a rollback stops both services and holds with that reason. Below `relay/` it still turns
the send queue off and moves late requests out of it. It changes no state or status there.
The export takes the rooms file alone, which may lie outside a relay directory, so it checks
no marker. The takeover does that before it uses the exported checkpoint.

The export, the takeover and the rollback accept a live root. A build without the `live`
feature, which is every released one, runs nothing else in it: `doctor`, `status`, `once`,
`run`, `pause`, `resume` and `panel` end with `marker` and create no binding. `collect`
shows `relay_config` in its preview, and ends with `recording` when it is applied. For a
live root whose marker and settings agree, both mean only that `collect` works on a
recording. There is nothing to restore or repair.

`legacy/checkpoint.json` is not there yet. The takeover reads the checkpoint from that path
only, and the rooms from `relay/local/runtime.json` only, so the export must name exactly
these two. An older checkpoint in that place could still pass the first takeover. If the
export answers `conflict`, stop. Do not remove, rename or export around that file before a
person has settled where it comes from.

### The service binding

```json
{
  "schema": "achan-service-binding/v1",
  "legacy": {
    "service": "synthetic.legacy",
    "definition": "/absolute/legacy.plist", "definition_sha256": "<64 hex digits>",
    "program": "/absolute/legacy", "program_sha256": "<64 hex digits>",
    "driver": "/absolute/legacy-driver", "driver_sha256": "<64 hex digits>"
  },
  "achan": { "service": "synthetic.achan", "...": "the same six fields" }
}
```

- The names and all six paths differ. A path is absolute and free of links. An unknown
  field, a missing one or a digest in another form refuses the whole file.
- `program` and `driver` are the executables that the system shows for the running
  processes. For a script that is its interpreter, so bind a native program.
- Every process of a bound program counts as that relay, whatever it was started for.
  Only the command itself is left out. Give the new relay its own copy of `achan`, so
  that an `achan` in use for something else does not stop the change.
- Every check reads the six files again. One changed byte blocks as `untrusted_program`.
- The definition is an XML property list of at most 1 MiB. Its `Label` is the bound
  service, and its `Program`, or else the first of its `ProgramArguments`, is the bound
  program, written exactly as in the binding. `ProgramArguments`, if it is there, is an
  array of one or more strings. Another format or a `BundleProgram` blocks as
  `untrusted_program` too, even with the right digest. So does one wrong value anywhere
  in it, such as
  `<boolean>true</boolean>`, a key without a value or one that its dictionary repeats.
  Numbers are finite and written in decimal, a date as `2026-01-02T03:04:05Z`, and data
  is not empty and has its full padding. These four hold no entity. A dictionary whose
  only key is `CF$UID` does not hold a number, because the system reads that as another
  type of value. At most about 500 arrays and dictionaries may stand inside each other.
- What the system could read in another way than the check is refused as well: an encoding
  other than UTF-8, a CDATA section, a character written by its number (`&#38;`; `&amp;`
  is fine), an attribute other than `version="1.0"` of the `plist`, a carriage return, a
  byte order mark after the first character, a comment without content (`<!---->`), a
  processing instruction and declarations inside the document type. An XML declaration has
  the form `<?xml version="1.0" encoding="UTF-8"?>`, or none stands there.
  `plutil -convert xml1` writes a definition in the accepted form.
- The first takeover records the names and paths of both services for this directory. From
  then on a binding with another name or path is refused as `service_binding`, also after
  a rollback, because that started the old relay again. New digests for the same files
  are accepted, so a repaired or updated file does not prevent the next step. The preview
  of a rehearsal has no binding, so it is refused in such a directory too. Use the
  bound command without `--apply` there. The same refusal meets a rehearsal that an older
  version began without recording its services. Start a new synthetic rehearsal in another
  directory instead.
- The domain is always the login session of the user who runs the command. Root is refused.

What the commands do to a service:

- The plan lists every call that can change one, as exact arguments, in order. `print`
  only looks and is left out. A service that is not loaded is not removed, so that call
  may be missing in the end. With `--apply` the plan comes first, and if it cannot be
  written, nothing is changed.
- Without `--apply` the command also checks its own step. `wrong_phase` means that it does
  not follow from the current phase, and `not_running` that a collection has no running
  new relay. A batch that the new relay did not finish blocks a rollback, but not the
  next collection, which completes it.
- `--json` writes one document, with the plan as its first field. An interrupted command
  leaves it incomplete. Then run the same command without `--apply` to see the state. A
  command that is refused before it has a plan, as with an unusable binding or tool,
  writes `applied: false` and no `plan`.
- `applied` is `true` after a completed change. `null` means unknown: the change may be
  unfinished, and `next` says how to look. For a takeover and a rollback, `false` means
  that no call was made that can change a service. The record of the takeover can still
  have new entries, and the same command goes on from there. For a collection, `false`
  means that no file was changed either. That is so for every error before its first
  possible change, such as a service tool that does not answer at the first look. Any
  error after that point leaves `null`.
- A hold stops both services, also during a collection. Those calls are listed too.
- Stopping disables the service first, so that it does not come back with the next login.
  No process is sent a signal. The removal and the end of the processes share one wait of
  30 seconds, the time of the checks included. After it the change stops with an error,
  even if the last process ends a moment later. Then repeat the same command.
- Only exit codes are read. A code with no known meaning, a call without an answer in ten
  seconds and an unreadable file or process are errors, never a "no". The code of a
  removal (`bootout`) is the one exception. It is not reported, because the tool can
  remove a service and still answer with a failure. The wait above decides instead: the
  change goes on only after the service and its processes are gone.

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
- After a full batch the new relay notes the room that its next cycle begins with. The
  old checkpoint has no place for it, so a rollback keeps it in the takeover journal,
  and the next takeover gives it back. Without a full batch there is no such entry.
- The new relay's state is read only in the exact form it is saved in, with a checksum.
  That finds damage. It does not vouch for a state that someone edited and sealed
  again: such a state can hide messages that were never published.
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
pause. A request to pause that still waits in a live root counts as a pause, also one that
cannot be read. One to resume is dropped. So is every request that waits when an old state
is imported. If the old checkpoint changed since the last agreement, its own setting is the
newest choice. A collection resumes the new relay, which counts as a resume. If the new
relay's state cannot be read, the rollback returns the error. If it is damaged, the
rollback holds.

A rollback that met both a hold and an error that cannot be repeated ends in `held` and
still returns that error.

A service call or a look at the processes without a clear answer returns the error
`service_tool`. What follows depends on the phase, so run the same command without
`--apply` first:

- `held`: a start was already tried. Both relays were told to stop and sending is off.
  Clear the reason as below and roll back. A takeover cannot be repeated from here.
- Any other phase: the call was not part of a start. Repeat the same command.

`start_timeout` means that a service was loaded, but its program did not run within the
wait. Often a condition in its definition keeps the program from starting. The start ends
in `held` with `start_failed`, and both relays were told to stop. Clear that condition
and roll back.

### Leaving a hold

| Reason | Reconcile |
| --- | --- |
| `forward_state` | The new state is missing, damaged or behind the record. Restore the newest `progress.json` and `file-claims.json` with their bus |
| `older_checkpoint` | The old checkpoint is behind the record. Restore the newest one |
| `checkpoint_changed` | Both copies moved on since they last agreed. Find the second writer and restore the last agreed checkpoint |
| `unfinished_publication` | The new relay pinned a batch it did not finish. Decide who completes it before changing owner |
| `room_changes` | Rooms were registered or changed in the new relay. Apply them to the old configuration by hand |
| `incompatible_protocol`, `room_mapping`, `relay_config` | The checkpoint and the relay settings no longer match. Restore the ones used for the takeover. `relay_config` in the preview of `collect` on a live root is [no fault](#the-takeover-directory) |
| `file_evidence`, `checkpoint` | Evidence is damaged or missing. Restore verified files together with their bus |
| `send_evidence` | A completion does not match its request, or the marker or result of a verified attempt is gone or changed. Check by hand whether it was sent, then restore the right file |
| `dual_ownership`, `respawn`, `untrusted_program`, `service_definitions` | A service changed around a start. Restore its definition and program |
| `send_setting` | The setting is missing or unreadable. Restore it with sending off |
| `relay_marker`, `relay_binding`, `relay_state_present` | The relay directory is not the one that was taken over, its marker and settings name different kinds of root, or it holds unknown state. Restore it |
| `sending_on` | Sending was on right after a start or before a collection. Find the writer of the setting and block it first |
| `start_failed` | A start, or a check after it, failed. Check both services and the setting. After `start_timeout`, check the conditions under which the definition starts the program |

The preview keeps showing the reason until then. Run the rollback again after
reconciling. It is the only way out of a hold, and there is no override.

`rollback` enables the old service again before it starts it. A disabled service stays
disabled when a command is interrupted, also after a restart of the machine. If achan
itself cannot run anymore, the operator can bring the old relay back by hand, after
checking that sending is off in its own settings. This is unverified too:

```sh
/bin/launchctl enable "gui/$(id -u)/$old"
/bin/launchctl bootstrap "gui/$(id -u)" "<legacy definition>"
```

## Preview blockers

Without `--workspace` the preview reads the physical current directory. Any other
relative path is refused as `non_canonical`, and the error asks for an absolute path.

`dual_ownership`, `respawn`, `untrusted_program`, `service_definitions`,
`send_setting`, `send_evidence`, `relay_config`, `relay_marker`, `relay_binding`,
`relay_state_present`, `unfinished_rollback` and the evidence reasons above. After a
hold, its saved reason is listed too. The plan of a command can add `wrong_phase` or
`not_running`, as [above](#the-service-binding). The output has only the phase, counts,
compatibility and these names.

Unknown top-level and room fields are kept. An unknown field inside claims, counts,
dedupe or file evidence is refused, because it could change their meaning.

## Offline transcript checks

The optional `live` library feature exposes a converter for synthetic Accessibility
dumps. The expected room, window, scan and
time are checked independently of the dump. This fixture format does not settle
the helper wire protocol or verify a device.

The tests in `crates/achan-relay-kakao/tests/dump.rs` use text bubbles and
named file rows with a Save control. A long preview keeps its visible text,
`text_truncated: true` and `expanded: false`. A trailing ellipsis alone is
literal. With an unlabeled button the read requires one identifiable expansion
control below the text and a final ellipsis before any trailing whitespace.
That whitespace stays in the message. A labeled button in the expansion
position is ambiguous and refuses the read. In the synthetic text layout
the sender precedes the body and the clock follows it. A clock-shaped
label in the sender position refuses the read. Nothing is pressed or saved.

In a synthetic file row the fixture marks each non-clock `AXStaticText`
with `file_field` set to `filename`, `sender` or `metadata`. Exactly one
`filename` value is required, even for an outgoing file. The name can lack
an extension. Its path is null. The converter never guesses a filename from
the order of labels, a sender, a date or a size. A missing or repeated
filename, a blank value or a file annotation outside a file row refuses the
read. The future helper protocol must establish how to identify these fields.

Missing dates are estimated backwards in KST.
A tooltip uses a four-digit year first or a US month/day/year with a two- or
four-digit year. Two digits are in the 2000s. Dates before 2000 are refused.
At least two framed rows with consecutive indices are required, counting the
viewport aggregate if present. Only a last empty row with the exact frame of
the transcript is a viewport aggregate. Other empty rows refuse the entire read.
An incoming file needs a separate sender label. A file without a sender
needs clear outgoing geometry. Date separators, join notices,
photo-only rows, ambiguous labels and groups without a readable clock are not
supported yet. Any of them refuses the read, even between valid messages. A name on
an outgoing bubble contradicts its side. An undated last clock just one minute
ahead of capture may have appeared during the read. Both refuse the read.
An empty or partially drawn table is never a successful empty result.

The converter accepts at most 100 messages, 64 items per row and 1 MiB of
JSON. Rows, items and frames require named fields. With prior history,
continuity requires a confirmed message at the watermark, or any confirmed
message if there is no watermark. Every skipped row must also have its own
committed record for the same room, ID and day, with no pending retry.
The replay ring alone or an ambiguous legacy alias cannot prove a write.

Occurrence numbers start at one in each view. If two identical messages
arrive in one minute and the first scrolls out, the second can take its ID.
With prior history the synthetic fixture must therefore indicate that the
entire first minute is present (`first_minute_complete: true`). A missing,
unknown or negative answer keeps the gap. The future helper must establish
this from the view boundary. Consecutive row numbers alone cannot prove it.

For example, the same text from the same sender at the same minute on
two days can share an ID. An exact later date produces a new event.
If replay skips the repeat and its estimated day conflicts with the
filed day, the converter reports a gap even with the watermark in view.
The check also flags a gap when the last filed message has disappeared.
Replay suppression stays unchanged.

A sender label identifies an incoming bubble even if it is wide.
An unnamed bubble needs a clear side before it can inherit a clock or sender.
The sender may have scrolled out even when the entire first minute is visible.
An incoming message without a sender then keeps `(unknown)`. Its ID can
change, so it may appear again. With prior history the read reports a gap
instead of silently treating that ID as a new message in a complete view.

The same feature has the calls to a screen helper, in `src/helper.rs`. They run
only against the fake program `tests/fixtures/relay/helper.sh`, over a draft
protocol that no real helper speaks. The caller pins the path, SHA-256, version
and code requirement of the helper. The file and its signature are verified
before each cycle. Only macOS can check a signature, so other systems refuse.
The calls are `check`, `status`, `open`, `read` and `close`. One room is open at a
time and is closed on every path out of it. A room that could not be opened
leaves the others. Any other failure opens no further room.

One live cycle joins these calls to the converter and the bus. Each room is converted as soon as it is read, and carries the time of
its own dump. A room whose view is too old, cannot be converted, or has an item
without a place on the screen is read once more after two seconds, because any
part of a row can be drawn last. A dump of another room, window or read, or one
from the future, fails the room at once. When the app loses focus while a room is in use, all checks run
again once in a cycle, unless a window may still be open. When the new messages
no longer fit into the saved state, the cycle ends as `batch_full`: the rooms
read so far are published, and the next cycle starts at the room that did not
fit and goes around to the ones before it. The limit
holds for one cycle. The portable reader has its own: it refuses a bus whose
messages within its `window_days` exceed 8 MiB in all rooms together, however
many cycles wrote them. Check that before a cutover. What was
read is saved before anything reaches the bus, so a cycle that is cut off is
published once by the next start, without opening the app. After a failure of
the environment the rooms read so far are published, the relay stays blocked
and the run stays due.

A daily run that midnight KST overtakes stays due as well, whether it ended
blocked, was cut off or was missed during sleep, downtime or a pause. It counts
for its own day, so the run of the new day still takes place at its time. Only
the last run whose time has passed is made up for, by one cycle, however many
days went by. The relay notes when it was first started and owes nothing from
before that. A run that the old relay had claimed counts as the last one, so
the first start after a takeover can make up for a later one. A rollback leaves
the note out, and the old relay runs the new day as usual.

### A live root

A build with the `live` feature of `achan-cli` runs these commands on a live root. They
read the real app, so each needs its own approval. No release has the feature, and the
tests use only the fake helper.

| Command | On a live root |
| --- | --- |
| `status` | Reads the saved state. It works while a loop runs, but not on a root that is not its own |
| `doctor` | Checks the helper and asks it for its state. It opens no room and writes nothing in the root |
| `once` | One cycle now, also while the relay is paused. It claims no scheduled run. It follows a request like `run` does |
| `run` | Repeats the cycle when it is due, until it gets `TERM`, `INT` or `QUIT` |
| `pause`, `resume` | Change the saved setting, then the status file. While another command holds the root they leave a request instead |
| `panel` | Refused with `marker` |

Opening a room can mark its messages as read, so the owner of each managed room has to agree
first. Record a yes as `"read_allowed": true` in the entry of that room under `rooms` in
`relay/local/runtime.json`. A missing entry is a no, and neither `managed` nor `send_allowed`
stands in for it. While a managed room lacks it, `once` and `run` read nothing and name
`registry` before the helper starts, so the run stays due. `doctor` checks the helper first and
then says the same. A batch that was already read is still published. The answer is written
neither to the bus, the saved state nor an exported checkpoint, so it can change without a new
root, and it takes effect at the next start. No export or takeover sets it. If the old relay
has a field of that name for a room that the new list names, the export is blocked with
`room_difference`. After a refusal `run` still waits for its next try, at most 15 minutes,
while `once` reads at once.

Settle the room list before the first start. The first `once`, `run`, `pause` or `resume` saves
it, also when it is refused for a missing yes, and a later change of `managed` is refused,
usually with `conflict`, and with `registry` when no managed room is left. If an owner says no
after that, the relay reads no room at all. Set up a new root without that room to go on.

The first `once`, `run`, `pause` or `resume` also binds a new root to its place. A relay
that is paused before its first start has no heartbeat yet. Its first `resume` gives it one.
When `pause` or `resume` answers `pause_unconfirmed`, the command did not finish, but the
setting may already be saved. Check it with `status` before a restart. Repeating the command
names the cause.

`run` holds the lock of the root as long as it lives. Until it ends, `doctor`, `once`
and a second `run` answer `busy`, and `pause` and `resume` leave a
[request](#pause-resume-and-stop-a-live-run). It reads `runtime.json` once, so a change of the
settings needs a new start. It waits 30 seconds after each turn. A turn looks whether a
run is due and writes the heartbeat to `bus/status/relay.json`, also while the relay is
paused, blocked or waiting. Within a cycle the heartbeat is written before a room is opened
and before it is read, so a slow call of the helper makes the gap longer. In that file
`blocked` names what keeps the relay from reading or publishing, or is null. The reason
stays until a cycle ends without one.

- After sleep or downtime one cycle makes up for what was missed.
- A clock behind the last recorded time starts no cycle. The heartbeat says `clock` until
  the clock has caught up. A clock that gives no usable time leaves the heartbeat to grow
  stale.
- A batch that was read but could not be published is tried again after 1, 2, 4, 8 and then
  every 15 minutes, and no room is read before it is published. A new start tries at once.
- The loop ends when its root is damaged or no longer its own: `storage`, `conflict`,
  `checkpoint`, `marker`, `binding`, `binding_corrupt`, `identity_unavailable`,
  `isolation`, `non_canonical`, `missing_directory` or `incumbent`. It also ends with
  `request` when a request cannot be read. `checkpoint` also
  says that something else changed or removed `local/progress.json`. The loop looks
  at the start of each turn and again right before each save, and leaves that file as it is.
  It also ends when it cannot write its heartbeat. Any other error is named there and
  tried again. A lookup of older messages ends it with `isolation` when the folder of a
  room has a visible entry that is no day folder, such as a link or a folder whose name is
  no date. The place of a message ends it with `storage` when it cannot be read, and with
  `isolation` when it is a link or below one. A message file whose size changes while it is
  read ends it with `conflict`.
- Some rows are not published but only compared with their stored message, such as most rows
  older than the last known one of their room. If that message is damaged or too large, the
  row is skipped and the file stays as it is. A row to be published that has such a file in
  its place is reported as `unreadable_message` and tried again.

#### Pause, resume and stop a live run

`pause` and `resume` answer `requested` when `run`, `once` or `doctor` holds the root.
That says only that the request was saved, so check the result with `status`. The newest
request counts. In a cycle, `run` applies it when the cycle ends, and a request to pause
ends the cycle after the open room. While `run` waits, it applies it within 30 seconds.
`doctor` applies none, and a `run` can end before it does. Then the next `run` or `once`
applies it first. A `pause` or `resume` that finds the root free takes effect at once and
replaces every request that waits, also a damaged one. An older request is dropped only
after the new choice was saved, so a crash in between does not bring it back. Only one
`pause` or `resume` works at a time. While another one works, or a takeover or rollback
holds the root, the answer is `busy` and no request is left, so repeat the command. That
includes the start of `achan` by a takeover, until the start is confirmed. Use neither
command during a first takeover: before the takeover holds the root, they can save a new
state there, and the takeover then stops with the hold `relay_state_present`. A request is
also applied while a cycle cannot be finished or published. If a request answers
`pause_unconfirmed`, it was left but may not outlast a loss of power.

`TERM`, `INT` or `QUIT` asks `run` to stop. It exits with 0 and answers with its health, like
`status`. A stop and a request to pause end a cycle in the same way:

- The room that is open is read to its end and closed. No other room is opened, and the helper
  is not started again. While the helper starts, no other call of it begins, and a call that
  fails then does not block the relay. A request to resume does not end a cycle.
- A read or a close that begins after the stop and fails does not count: the room is left as if
  it had not been opened. A call that has already begun when the stop comes keeps its result.
- What was read is published. If no room was read, only the heartbeat is saved.
- The run stays due, unless the last room was already open and could be read. The next cycle
  reads every room and publishes nothing twice. A stop counts as no failure and clears none. A
  room that failed on its own before the stop counts as usual if another room was read.
- A call of the helper that has begun is not cut short. It has a limit of 90 seconds for opening
  a room, 60 for reading it and 10 for the others, so a stop can take minutes. A service manager
  needs a longer exit timeout than that, or it kills the process.

A second signal ends the process at once. So can a kill, a crash or a loss of power. The next
start then goes on from the saved state and reads again what was not saved. Only the window of
a room can stay open. The next `open` of that room has to take it over, which the helper must
ensure. The window of a room that is never opened again stays open until someone closes it.

The live reader still needs a signed, versioned helper, and the owner's consent for each
room that it opens. No stage of the takeover is advanced by the converter, the
helper calls, the cycle or the loop.

## Exporting the old relay's checkpoint

```sh
achan relay kakao export --copy <dir> --rooms <file> --out <file>
```

All three paths are absolute and free of links. Making the copy needs its own approval.

- `--copy` is a private copy (mode 0700) of the old relay's `state` and `bus`
  directories and its `config.yaml`. Copy in the order below, and let nothing else write to
  the copy. The command reads names and contents, never file times, and does not change
  the copy. It does not follow a bus path from the settings.
- `--rooms` is the runtime file of the new relay. Its rooms and schedule decide what is
  exported, in that order. A difference in name, slug, chat ID, send permission or
  priority is a blocker, not a silent choice. So is another daily time or another
  number of seconds between cycles. The old relay uses 300 seconds without a setting
  and never fewer than 60.
- `--out` is a new file outside the copy. An existing file is never replaced (`conflict`).

For a takeover, `--rooms` and `--out` are the two files in the takeover directory that
[stage 3](#the-takeover-directory) names. A checkpoint anywhere else is never read.

The output has only counts and blocker names. A blocked export writes nothing.

The last scheduled cycle and the history entry with its KST start date and finish
time must agree on the outcome. The history counts include earlier attempts.
A cycle with new messages or files must also appear in full as the last cycle
with news. A quiet cycle can keep an earlier entry with news. Disagreement gives
`cycle_unreadable`. A linked pause marker gives `isolation`. Settings with YAML
references must fit an 8 MiB expansion budget for values and text, or the export
reports `settings_unreadable`.

| Blocker | What to do |
| --- | --- |
| `file_pending`, `resume_pending`, `send_in_flight`, `cycle_unfinished` | Let the old relay finish its work, then copy again. Do not edit the copy |
| `cycle_missing` | The old relay has not finished a cycle. Wait for one, then copy again |
| `cycle_blocked`, `cycle_paused` | The last cycle of the old relay stopped early, so it may have left rooms unread. Settle the cause or resume the old relay, let it complete a cycle, then copy again |
| `cycle_stale` | The old relay started or finished a later cycle, and its record is not there. The cycle is still running, it could not start, or its record could not be saved. Settle why in the old relay, let it complete a cycle, then copy again |
| `cycle_manual` | With a number of seconds between cycles, only a scheduled cycle shows when the next one is due. The last one was started by hand. Wait for a scheduled cycle, then copy again |
| `file_saving_on` | The old relay keeps no record of confirmed files that can be carried over. Decide on file saving in the old relay first. File claims are never made up |
| `room_renamed` | The history belongs to a room with another name. Settle the rename in the old relay |
| `room_difference`, `room_missing`, `room_unlisted`, `room_ambiguous`, `schedule_difference` | Align the new relay's rooms and schedule with the old relay. A field `read_allowed` in the old relay's room files is never taken over: remove it there for each room that the new list names |
| `settings_unreadable`, `files_unreadable`, `cycle_unreadable`, `claim_unreadable`, `rooms_unreadable`, `history_unreadable`, `failures_unreadable`, `request_unreadable` | Evidence is missing, damaged, too large, has an unknown form or may not be read by you. Each file is checked as a whole, also the parts that the export does not use. Copy again. If it stays, keep the old relay in service and settle the cause |

What the export leaves out, or cannot know:

- A cycle that was started by hand and whose record was not saved is known only from the
  status that the old relay writes every minute and starts anew after a restart. So copy in
  this order:
  1. After a cycle completed, and while none is running, pause the old relay and note the
     time. Do the same if it is paused already. From then on leave it running and start no
     cycle by hand. While it is paused it starts no scheduled cycle, but still writes the
     status.
  2. Wait until `bus/status/relay.json` has the `state` `paused` and a `heartbeat_at` more
     than one minute later than the time that you noted. The time in `state/paused` will not
     do: a second pause does not renew it. An earlier status can miss an attempt that could
     not start. If it takes more than three minutes, the status is not saved: do not copy,
     and settle the cause first.
  3. Copy, or stop the old relay and then copy. Do not start it again before the copy.
  4. Resume the old relay if it stays in service.
  If the pause cut a cycle short, the export says `cycle_paused` or `cycle_stale`. Resume,
  and begin again after the next completed cycle. The pause needs approval like the copy.
- The old relay remembers up to 400 IDs per room and the new one 200. The newest 200 are
  kept and `messages_left_out` counts the rest. The old relay writes two IDs per
  message, with and without its date, and the new one only knows the undated one. So the
  counts are IDs, and 200 of them stand for about 100 messages. Messages older than the
  newest one per room are held back by that time, not by their IDs. History of rooms
  that the new relay does not name stays in the copy (`rooms_left_out`).
- An ID does not reveal its day. On the day of the newest exported message only, a new
  message is taken for a known one if the same sender wrote the same text at the same
  minute on an earlier day that is still in the history. It is then not filed. From the
  next day on, such a message is filed.
- A message with a `|` in the sender or the text has another ID in the new relay than in
  the old one, because two such messages could share the old ID. The new relay looks for
  the message in the files stored under a known old ID. If they all have another message,
  it files the new one. If there is no such file, the old ID counts.
- The old relay's retry list is not copied, only counted. Of a failing room, the count
  and the last cycle are kept, but not the nights or the escalation.
- With a number of seconds between cycles, the wait starts at the end of the last
  scheduled cycle. The old relay runs earlier after a restart or to repeat a failed cycle.
  No file tells that, so the new relay may start up to one such wait later.
- The counts of messages and content differences start at zero.
- A finished request without a confirmed send becomes `unconfirmed`
  (`sends_unconfirmed`). It is never sent again. A finished request that is not a
  `kakao-send/v1` record with its own name as ID is `request_unreadable`. The old relay
  archives a request like that when it could not read it.
- Unknown top-level and room fields are kept, so they survive a rollback. An unknown
  field inside evidence is a blocker.

**Stop condition for a rollback.** A rollback ends with a checkpoint in the format above.
Nothing writes it back into the old relay's own files. Restarted on them, the old relay
continues from its last own cycle, and would file everything that the new relay
collected since then a second time. Do not start it on the real machine before a person
has settled that state. This is unverified, and stage 3 may not begin without a plan for it.

No released build has a command that reads the real app either, so an accepted
export does not make stage 3 possible by itself.

## Offline checks

```sh
cargo test --locked --offline -p achan-relay-kakao rollback -- --test-threads=2
cargo test --locked --offline -p achan-relay-kakao service -- --test-threads=2
cargo test --locked --offline -p achan-relay-kakao export -- --test-threads=2
cargo test --locked --offline -p achan-cli --test cli rollback:: -- --test-threads=2
# macOS only
cargo test --locked --offline -p achan-cli --features relay --test cli rollback:: -- --test-threads=2
cargo test --locked --offline -p achan-cli --features live --test cli relay:: -- --test-threads=2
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
- The old relay's checkpoint is a synthetic format, `achan-relay-checkpoint/v1`. The
  export maps the old relay's files to it. It was tested on invented files only. An
  export of real state must be compared with its copy before stage 3.
- The fake manager and the fake tool model loading, respawn, a busy driver and startup
  settings. They do not show how a real service manager behaves.
- A policy that restarts a program cannot be read from an exit code. The bound manager
  reports `respawn` only for a program that runs without its service. Check the
  definition by hand.
- The bound manager knows that the old relay cannot send only for the one process that a
  rollback started with sending off, as long as the setting stays readable and off. If the
  service restarts that process while the rollback still checks, it counts as sending and
  the rollback holds as `sending_on`. After a finished rollback the old relay is in charge
  again, and whether it may send is no blocker.
- `collect` runs the new relay's recording itself. Beside a real relay that holds its own
  locks it returns `busy`.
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
