# Device checklist of the live Kakao reader

Status: **written, never run.** The live reader has only met the fake helper of the
tests. This list is the device part of stage 1 of the
[takeover runbook](relay-takeover.md#stages). That stage stays unverified until a person
has recorded the results below.

This list approves nothing. Building, installing or granting something, touching the
device, opening a room and stopping a relay each need their own approval. A passed list
does not start stage 2 or 3 either.

## Before the first step

Do not begin while one of these is missing. Assign each role to a person and record that
privately. The expected results follow version 1 of the agreed protocol,
`docs/reader-protocol.md` in the helper's repository. If the pinned release reports more
than that version establishes, correct the affected steps before the run.

| Needed | From | Record |
| --- | --- | --- |
| A signed release of the helper from its own repository. achan never builds or signs one | Helper maintainer | Release version, SHA-256 and code requirement |
| The reviewed commit of achan speaks the agreed protocol `agent-kakao-reader/v1`, and no longer the draft | achan maintainer | Commit |
| Approval for part A, and another one for part B, each with a date and an end | Device operator | Yes or no, for each part |
| The rooms of the test. The owner of each one agreed that it is opened, which can mark its messages as read | Provider account owner | Number of rooms, and one yes for each |
| Accessibility for this helper, granted by the owner beforehand in the system settings. It is a program of its own, so a grant for another one does not count. It needs no Automation | Device operator | Granted or not |
| For A5, A7 and part B: no other program drives the app. If the old relay runs on this device, use another one, or get a separate approval to stop it and a time to start it again. Otherwise it can open the app or a room during these steps | Relay operator | Which of the two, exit codes before and after |

Use a room made for the test, with members who know about it. Do not begin with a room that
people need. Keep names, accounts, hosts, paths and message content out of the record. Write
down counts, digests, exit codes and error names only.

### The program and the root

No release contains the live reader. Build it from the reviewed commit, and note the commit
and the digest. Keep the file out of the search path, so that no other command finds it.

```sh
cargo build --locked --release -p achan-cli --features live
shasum -a 256 target/release/achan
```

`$achan` is the absolute path of that file and `$root` that of a new, private directory
(mode 0700) without links. No other tool reads or writes it. It holds exactly this:

| Path in `$root` | Content |
| --- | --- |
| `.achan-relay` | One line, `achan-relay-live/v1`, with its line break |
| `bus/`, `local/` | Empty directories, apart from the next file |
| `local/runtime.json` | `achan-relay-runtime/v2` with `rooms`, `schedule` and the pinned `helper` in `live`. Every room has `"send_allowed": false`, and every test room is managed. Leave `read_allowed` out for now |

The first `once`, `run`, `pause` or `resume` ties the root to its rooms and its schedule,
also when it is refused for a missing yes. After that only `read_allowed` can change. Use a
new root for another list of rooms, for example when an owner says no after all, or for
another schedule. Never copy state from the old relay into it.

The **main root** is the one of part A and of every step that names no other. Give it all
rooms of these steps, at least two, and an interval schedule. B5, B6, the small room of B7,
B9 and the daily run after B20 each need a root of their own. Before its first `once` or
`run`, every new root goes through A2 and A3: `doctor` answers `registry`, each owner of its
rooms has agreed and `read_allowed` says so, then `doctor` answers `"ok": true`. Only one root
is in use at a time.

## Stop at once

Stop, keep the root as it is and record the step when one of these happens:

- A digest, version, signature or exit code differs from the recorded one.
- The system asks for a permission, or one would have to change.
- The app shows a dialog, or something is typed, sent, saved, expanded or pressed that the
  step does not name.
- A room is opened that is not on the list, or whose owner did not agree.
- A message is missing, doubled, in the wrong room, or under a wrong sender or time.
- Another program drives the app, or the old relay behaves differently.

Do not repair or repeat a stopped step under the same approval. An error that a step
expects is no reason to stop.

## Part A: no room is opened

The old relay can stay in service, except during A5 and A7. `<helper>` and `<requirement>`
are the pinned values.

| Step | Do | Expect |
| --- | --- | --- |
| A1 | `codesign --verify --strict -R="<requirement>" "<helper>"` and `shasum -a 256 "<helper>"` | Exit code 0 and the digest of the release |
| A2 | `"$achan" --workspace "$root" relay kakao doctor --json`, with the app open and the screen unlocked | `registry`, because no owner's answer is in the settings yet. The helper was checked before that |
| A3 | Write `"read_allowed": true` for each room whose owner agreed. Then `doctor` | `"ok": true` |
| A4 | `doctor` with a changed digit in the pinned digest, and then with another `version`. Restore the settings after each | `helper` both times |
| A5 | `doctor` with the app closed. Open it again, then `doctor` with the screen locked | `screen` with the app closed. With the screen locked `screen` too, but only if the helper can tell. It may answer that it does not know, and `doctor` then goes on. Record that as `lock not detected`. The check of the lock stays unverified, and the step has not failed |
| A6 | List the files in `$root` with their digests | Only the marker and the settings. `doctor` wrote nothing |
| A7 | Note how many unread messages the app shows for each test room. Take `read_allowed` out of one managed room. Run `doctor`, and only if it answers `registry` run `once`. Then put the line back. The answer of a room that is not managed does not count: without it `once` would open the others | `registry` both times. No window opened, the unread counts are the same and `bus/` has no message. From now on the root is bound to its place and to its settings |

To run a command behind a locked screen, start it with a delay, such as
`sleep 30; "$achan" ...`, and then lock the screen.

## Part B: rooms are opened

Begin only after part A passed and with the approval of part B. Watch the screen during
every step. Compare with what the app shows, not with another tool.

Before each step, check that no window of a test room is open, unless the step says otherwise.
Close a leftover one by hand while no cycle runs and no helper process is left. The reader
never closes a window that was open before, so a leftover one changes the result of every
later step in that room.

### One cycle

Have a person send the messages of a step by hand, from another account.

Before B1, prepare each managed room of the main root and close its window. Do the same for
every room of a new root that a step expects to be read. The view must be filled with short
known texts, without a date line, a join notice, a photo or a file, because one such row makes
the whole room unreadable. Do the same again when a new day has begun. The small room of B7 is an
exception: leave it with a few short texts that do not fill the view.

After each `once`, note `failed_rooms` and `truncated` of `status --json` too. A cycle in
which a room failed can still end with exit code 0. The helper cannot tell yet whether the
first minute in view is complete. Until it can, every read of a room with earlier messages
counts as truncated, so that count alone proves nothing.

A message from another person loses its sender label when the start of its run scrolls out of
the view. A later read can then store it again, with the sender `(unknown)`. This is a known
limit and no reason to stop. Count these copies apart from the other results.

| Step | Do | Expect |
| --- | --- | --- |
| B1 | Three short texts in one room, then `once` | Exit code 0 and `failed_rooms` 0. The window of each managed room opens and closes once. Each visible message of every room is on the bus once, with its minute and its sender. The sender is `(unknown)` only where its label is above the view |
| B2 | `once` again without a new message | `failed_rooms` 0 and no new message on the bus. The digests of the stored messages are the same |
| B3 | Two new texts, one of them twice in the same minute, then `once` | Exactly the new ones, the repeated text twice |
| B4 | A long text that the app shortens, then `once` | The visible part, with `text_truncated: true` and `expanded: false`. Nothing was expanded |
| B5 | A file, then `once` | An unreadable row, as described below, because the helper cannot tell which label is the file name. Nothing new in the download directory |
| B6 | A photo without text, then `once` | An unreadable row, as described below. This kind of row is not supported yet |
| B7 | A room of the main root with many messages, then `once` there. After that a room with too few messages to fill the window, then `once` in its own root | The room with many: the same rows as in the app. The small one: the same, or an unreadable row if its view shows a date line or a notice. An empty or partly drawn table is never a success |
| B8 | In a room that was read before, more new messages than one view holds, then `once` | The visible ones once each, and the room counts as truncated |
| B9 | Two rooms, one of which has a title that two test chats share, then `once` | `failed_rooms` 1. The ambiguous room is not opened. The known texts of the other one are published |

An unreadable row gives this result in a root with one room: the room is opened, read and
closed, and then once more. `once` exits with 1 and the error `stale_dump`, `failed_rooms` is 1
and nothing of the read is published. With any other error, such as `selection`, or if the
room was not read, the step has not shown what it is for and does not count.

B5, B6, the small room of B7 and B9 each use a [new root](#the-program-and-the-root) with
rooms of their own. A room with a file, a photo or a date line stays unreadable until that row
has left the view, and the ambiguous one fails in every cycle.

If the pinned release names the labels of both the file name and the sender, and the rest of
the view is readable, B5 expects one record with that name and without a path instead. With
the file name alone the read is still refused, because the file came from another person.
Record which of these applied.

### Interruptions of a cycle

Use at least two rooms. Repeat a step up to three times if the moment was missed, and record
how often.

Before every try of B10 to B13, B16, B18 and B19, send a new text that no other message
repeats to the room that will be open. After the interruption, count it on the bus. After the
next cycle it must be there exactly once.

- B16 and B18 let the open room finish, so the text must be there exactly once already while
  `status` says `paused`, or when `run` has ended, and before you resume or start again. If it
  is missing, the step has failed, even if the next cycle publishes it.
- B13 and B19 only count as a recovery if the text was not on the bus before the next cycle.
  Otherwise the moment was missed.

Except in B10 and B11, nothing may take the focus from the app while a room is open. Start the
commands of B13, B16, B18 and B19 with a delay before the cycle begins, then bring the app to
the front:

- B13, one line: `"$achan" ... once & pid=$!; sleep 5; kill -KILL "$pid"`.
- B16, in the second terminal: `sleep 5; "$achan" ... pause`. Never a signal, which ends `run`.
- B18 and B19, in the second terminal: `sleep 5; kill -TERM <pid>`. For B19 use one line with
  both signals, `sleep 5; kill -TERM <pid>; sleep 1; kill -TERM <pid>`.

Choose the delay so that it ends while the room is open. Do not click or type until the room is
closed. If the app lost the focus, or the command came before or after the room was open, the
try does not count.

After B13 and B19, wait until the helper process of that cycle has ended too, before you start
`achan` again. It runs in a process group of its own and can still open or close the room. If
no window is left then, the try does not count for the reuse of a window, even if the text is
not on the bus.

| Step | Do | Expect |
| --- | --- | --- |
| B10 | Bring another app to the front while a room is open | The room is opened once more, or the cycle ends with `screen` and opens no other room |
| B11 | Lock the screen while a room is open | `screen`, or a failed read. No other room is opened. After unlocking, the next cycle publishes what is missing |
| B12 | Open the window of a test room by hand, then `once` | The room is read and its window stays open, because the reader never closes a window that was open before. Then close it by hand |
| B13 | End `achan` with `KILL` while a room is open, by its process ID. Then `once` | The room is read through the window that stayed open, and no second one opens for it. That window stays open, because the helper cannot tell who opened it. Then close it by hand. That is part of the test, not of the recovery |

### The loop

Use the main root. Start `run` in a terminal and note its process ID. The commands come from
a second one. After a step that ends `run`, start it again and note the new process ID.

| Step | Do | Expect |
| --- | --- | --- |
| B14 | `run` for at least three cycles, with new messages between them | Each message once. `status` works meanwhile and the heartbeat moves on |
| B15 | `pause` while `run` waits. Go on when `status` says `paused`, and wait for longer than one interval. Then `resume` | `requested` both times. `status` says `paused` within 30 seconds and no room is opened. After the resume it says `running` within 30 seconds |
| B16 | `pause` while the first room is open. Go on when its window is closed and `status` says `paused`. Then `resume` | The open room is read and closed, and no other one is opened. Its new text is on the bus once while the relay is paused. After the resume `status` says `running`, and the next cycle reads the rest and adds no second copy |
| B17 | `doctor`, `once` and a second `run` while the first one lives | `busy` each time |
| B18 | `kill -TERM <pid>` while a room is open | The room is read to its end and closed. Exit code 0. Its new text is on the bus once before the next start, and the next cycle adds no second copy. Record how many seconds it took |
| B19 | In a new `run`: `kill -TERM <pid>` while a room is open, and the same again before that room is closed | The process is ended by the signal, at once. The next start publishes each message once. A window that stayed open is handled as in B13 |
| B20 | With `run` started again, wait until a cycle has ended. Note `cycles` and `last_cycle_finished` of `status --json`, then let the device sleep for longer than three intervals. Wake and unlock it, and look again as described below | `cycles` is higher by exactly one, not by one for each missed run |

For B20 choose an interval of at least 5 minutes when you set up the main root, so that a
second cycle would be seen. After the wake, wait until `last_cycle_finished` has changed. Then
look at `cycles` for two more minutes, and stop before the next run is due, one interval after
that cycle began. If `cycles` had already changed during the sleep, the try does not count.

Then repeat B20 for a daily run. End `run` of the main root. Prepare a new root whose daily
time is far enough ahead to finish its A2 and A3, and start `run` there. Check with `status`
that it has a heartbeat before the daily time, because the relay owes no run from before its
first start. Let the device sleep through that time and wake it before midnight KST. One cycle
makes up for the run.

### Readers of the bus

| Step | Do | Expect |
| --- | --- | --- |
| B21 | End every `run`. Count the messages in `bus/` of the main root. Copy that `bus/` and read the copy with each tool that will use the bus, the portable reader as described below | Each accepts it, with that count and the same IDs. The portable reader reports none as incomplete |
| B22 | From the old relay's bus, with its owner's approval, add up the sizes of the whole message files of all rooms that the portable reader will scan, over all KST date directories from `window_days` days ago through today. Do it for the busiest such stretch. Also count the entries of the fullest directory that the reader lists, whatever they are, and note the size of `media/captured.jsonl`. Then, if the owner approves a private copy of that bus, read it as described below | At most 8 MiB for all rooms and days together, 4,096 entries in each directory and 8 MiB for that file. The reader accepts every day of the copy in turn. At the end no selected room is missing, and the number of messages is the counted one and not zero. The sums alone are not enough, because the reader also limits its saved state, which grows from day to day. Without the copy, record the capacity as unverified. Settle either before stage 3 |

The reader takes only a marked, private workspace, never the root itself. Make a new private
directory with this content, then run `achan --workspace <directory> io kakao collect --json`
with a normal build:

- `bus/`, the copy.
- `.achan-kakao` with the line `achan-kakao/v1`, and the fixture's `workspace.config.yaml`, as
  in [Offline Kakao relay copy](../tests/README.md#offline-kakao-relay-copy).
- `kakao.json` in the form of the [fixture](../tests/fixtures/io/kakao/kakao.json). `registry`
  names each managed room of the main root exactly as in its settings. `now` is a KST time
  after the last message, and `window_days` reaches back to the first one. `channel` stays
  `incoming`.

It writes only below `inbox/` of that directory. The IDs are in `inbox/auto/kakao/_index.json`.

For B22 make another such directory with the copy of the old bus. Its `kakao.json` differs:

- `registry` is the one of the later service, not the test rooms of the main root.
- `window_days` is the one of the later service.
- `now` changes with each run. It is the end of one day in KST, such as
  `2026-01-10T23:59:59+09:00`.

Run the command once for every calendar day, in order, from the first date directory of the
copy to the last. Change only `now` between the runs, and keep the directory with its
`inbox/`. A service that reads all the time keeps what it saw on the first day of its window,
also after those messages have left the index. One run in a new directory does not have that
state, so it can pass where the service would stop with `checkpoint_limit`. Every run must end
with exit code 0 and report none as incomplete.

Check the index after the last day of the busiest stretch, and again after the last run.
Before that, count for each selected room the messages in the directories of that window whose
`sent_at` is not earlier than `now` minus `window_days` days, or is missing. The index must
show the same `message_count` for each room in `surfaces`, where a room without such a message
does not appear, and their sum for all rooms. `missing_surfaces` and `ambiguous_surfaces` must
be empty. A result without messages, or with other rooms, proves no capacity. Record the size
of `inbox/_state/kakao.json` after each run and report the largest.

B22 counts `window_days` + 1 directories. The reader adds up each file there before it looks
at the time of a message, so neither one day nor the messages in the window alone are enough.

## Not covered here

These stay unverified on a device, also after a passed list:

- A dialog of the system or the app during a cycle, and a helper that does not answer. Do
  not provoke either. The tests cover both with the fake helper.
- The lock of the screen, if A5 recorded `lock not detected`, and the app's own lock.
- A wrong clock. Never change the clock of the device for a test.
- A full disk and a loss of power.
- Sending, saving files and expanding long messages. The reader has no command for them.
- Reading files, photos, date lines and join notices. A room that shows one fails until it
  has left the view. Record how often that happens in part B.
- The service that starts the relay, and its exit timeout. Those belong to stage 3.

## Afterwards

1. End `run` with `TERM`. Close every window of a test room that is still open by hand.
2. Set `read_allowed` to `false` for every room.
3. Start the old relay again if it was stopped, and compare its exit code with the one from
   before. Check that it finished a cycle.
4. Remove only what this list added: the build, every root and the directories of B21 and
   B22. They hold message content, so agree with the owner on when. A permission that was
   granted for the test is taken back by the owner, if it is not needed any more.

Record for each step its number, `passed`, `failed` or `not run`, the exit code, the error
name, the counts and the digests, together with the commit, the digests of both programs,
the helper's version and the version of the system and of the app. A step that was not run
stays unverified. If a step failed, stage 1 has failed: the old relay stays in service, and
the list begins again from A1 with a new root after the fix.
