# achan

`achan` imports offline drops and reviews meeting sources in an isolated workspace. See the [fixture guide](tests/README.md) before testing with sample data.

## Install

### Standalone from a release

This example uses GitHub CLI to download [achan v0.1.12](https://github.com/STAIxBWLB/agent-channels/releases/tag/v0.1.12),
verify the checksum and build provenance, and install `achan` in
`$HOME/.local/bin`. Use macOS 13 or later or Linux with glibc 2.17 or later.
Alternatively, [build from source](#standalone-from-source).

For the [Channels panel](#channel-status), uncomment the line that extracts
`console/plugin.ts` before running the example, then register the plugin manually.

```sh
(
  set -eu
  repo=STAIxBWLB/agent-channels
  tag=v0.1.12
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-aarch64) target=aarch64-unknown-linux-gnu ;;
    Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
  esac
  stem="achan-$tag-$target"
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  cd "$work"
  gh release download "$tag" --repo "$repo" -p "$stem.tar.gz" -p "$stem.sha256"
  # The macOS sha256sum accepts an empty checksum file, so prefer shasum.
  if command -v shasum >/dev/null; then
    shasum -a 256 -c "$stem.sha256"
  else
    sha256sum -c "$stem.sha256"
  fi
  gh attestation verify "$stem.tar.gz" --repo "$repo" --source-ref "refs/tags/$tag"
  tar -xzf "$stem.tar.gz" achan LICENSE
  mkdir -p "$HOME/.local/bin"
  install -m 755 achan "$HOME/.local/bin/achan"
  # tar -xzf "$stem.tar.gz" -C "$HOME/.local/bin" console/plugin.ts
  "$HOME/.local/bin/achan" --version
)
```

Add `$HOME/.local/bin` to your `PATH`. The archive also contains the project
license and third-party notices together in `LICENSE`.

### Standalone from source

Use Rust 1.93 or later from the repository root. Put Cargo's binary directory (normally `$HOME/.cargo/bin`) on `PATH`.

```sh
cargo install --locked --path crates/achan-cli --bin achan
command -v achan
achan --help
```

### Suite availability

With Agent Suite 0.1.29 or later, run `asuite install achan` to install
`achan` 0.1.1 or newer. `asuite install --all` skips this opt-in tool.

To use a specific workspace, set `workspace` under `[tools.achan]` in the
Suite configuration. Preview registration of the read-only MCP server with
`asuite sync --tools achan`, then run `asuite sync --tools achan --apply`
to register it. From v0.1.5, the same two commands also link the four
[channel skills](#channel-skills-and-inbox-commands) into the selected hosts.
With Suite 0.1.50 or later, a preview or `--apply` without `--tools achan` adds
neither the server nor the skills, and keeps those already in place. `--undo`
without a tool name also undoes the setup of `achan`. Earlier versions can change
the server and skills without that option: 0.1.29 to 0.1.49 link the skills of
`achan` 0.1.5 or later, and 0.1.29 also registers the server for a configured
workspace. Review the server and skill rows in the preview before `--apply`.
For workspace and sync details, see the README for your
installed Suite version, for example
[Install achan on request in Suite 0.1.29](https://github.com/STAIxBWLB/agent-suite/blob/v0.1.29/README.md#install-achan-on-request).

Suite does not register the Channels panel yet. Follow the manual steps in
[Channel status](#channel-status).

From v0.1.1, `achan manifest --json` prints the tool name, package version,
read-only MCP tools and console plugin declaration without a workspace.

## Channel skills and inbox commands

Choose a skill by the effect of the request. The [migration guide](docs/skills.md)
maps the existing provider and inbox rules to commands and documents the
limits of this rehearsal. Use v0.1.5 or later for these additions.

| Goal | Skill | Boundary |
| --- | --- | --- |
| Find mail, read chats, download or stage files | `achan-fetch` | Can create pending items |
| Summarize, propose a route or extract task candidates | `achan-triage` | Proposals stay in the item. Task extraction is read-only |
| Preview an approved filing or review leftover copies | `achan-file` | Files in a synthetic rehearsal, or in a real inbox the owner opened. Cleanup only in the rehearsal |
| Draft, reply, upload, share or change a remote resource | `achan-send` | Separate signed approval and an opt-in adapter for outbound messages |

```sh
achan skills list --json
achan skills export ./channel-bundle --json
achan manifest --json
achan io describe mso --operation mail.read --json
```

Export creates one directory per skill under the chosen directory. Repeating
it accepts identical files and refuses conflicts and links. Pick a fresh
directory outside host skill directories. Suite owns registration. The binary
embeds the same files as the archive, including references and helper scripts.
Configuration stays local. No login, registration, relay change or provider
call is part of discovery or export.

Use `--operation` when the request names a specific operation. Without it
the provider report lists every operation. The catalog's `route` is still
`provider`, `delegated` or `unsupported`. Each row's `live_route` selects `tool` for the seven
outbound operations below and `skill` for other operations. On Unix
`implemented` reports the available outbound code independently of the
account's authorization. Discovery grants no access. A tool refusal ends
the attempt. Settings cannot promote a route. Use the row's `next` guidance
and check `doctor --provider` on failure.

### Check provider tools

```sh
achan tools check --json
achan tools check --provider mso --json
achan tools export ./channel-tools --json
```

The local inventory inspects executable files without running them or
reading workspace settings, sessions or grants. It checks absolute PATH
entries and fixed system paths. A missing command, a non-executable file
and a missing native gws binary have separate statuses. The package list
stays unchecked until the separate probe below. Even a successful inventory
reports `authorized: false` and `runnable: false`.

| Provider | Local prerequisites and setup |
| --- | --- |
| `gws` | Supply the native `gws` executable or install `@googleworkspace/cli` through npm with Node.js and its native payload. Preserve the configured `io.providers.gws.gws_binary` wrapper. |
| `mso` | Install Node.js and the npm package `@pnp/cli-microsoft365` for the `m365` command. Preserve the configured `io.providers.mso.command` wrapper. |
| `telegram` | Session reads use Bash and the shared Python environment with Telethon and PyYAML. If absent, provision the shared environment with `askill env sync --apply`. The bot adapter uses the system Python standard library. |
| `kakao` | Local bus replay is built into `achan io kakao`. Live relay setup and the verified queue have separate owners. |
| Shared | Supply system OpenSSH with `/usr/bin/ssh-keygen -Y verify` support for approvals. The outbound adapter requires `/bin/sh` and Python 3.9 or later at `/usr/bin/python3`. |

Check existing installations first. Keep the workspace's serializing
wrappers in place for provider reads. Inventory checks the underlying
commands only. It cannot verify a wrapper, token, active account or
service. Do not bypass a wrapper when a provider operation fails.

On Unix, export writes the [adapter and setup guide](adapters/README.md)
and a version probe as non-executable files. It reports SHA-256 digests,
accepts identical files and refuses links and conflicts. Choose a new
directory outside skill and operator directories. This never enables a
binding or creates credentials.

For a version check, set the variables below to reviewed absolute paths.
Use the shared interpreter selected by the Telegram helper, keeping its
virtual environment path intact. Omit unrelated flags for a partial check.

```sh
/usr/bin/python3 -IB ./channel-tools/scripts/check-provider-tools.py \
  --gws "$GWS_BIN" --m365 "$M365_BIN" --node "$NODE_BIN" \
  --python "$SKILL_PYTHON" --bash /bin/bash --ssh-keygen /usr/bin/ssh-keygen --json
```

This separate probe runs trusted commands with a temporary home and
bounded output. It skips the npm gws installer, checks Python package
metadata without importing the packages and reports only version numbers
and status. macOS denies network access for child commands through
sandbox-exec. On Linux use a network-disabled environment for offline
checks. A service login is never required.

#### Compare with the latest stable packages

Add `--latest` to the exported probe for an explicit online comparison.

```sh
/usr/bin/python3 -IB ./channel-tools/scripts/check-provider-tools.py \
  --gws "$GWS_BIN" --m365 "$M365_BIN" --node "$NODE_BIN" \
  --python "$SKILL_PYTHON" --latest --json
```

Only this mode requests public npm latest and PyPI release metadata for
the specified provider tools. It uses fixed package paths over HTTPS,
without credentials, local versions or redirects. It never installs or
updates software. Node.js, Python, Bash and SSH are runtime checks only.
The local `status` stays separate from the registry `comparison`.
Exit 0 requires successful probes and a `current` match for all selected
packages. Exit 1 means a local check failed or a package needs review.

| Comparison | Action |
| --- | --- |
| `current` | Installed and published versions match. Verify permissions separately. |
| `update_available` | Test the new version in an isolated prefix or virtual environment before updating the managed installation. |
| `ahead` | Check the installed build and registry. Never downgrade automatically. |
| `unknown` | Check connectivity, metadata or missing tools. A failed check cannot establish freshness. |

On 2026-12-27 the tested versions were [gws 0.22.5](https://github.com/googleworkspace/cli/releases/tag/v0.22.5),
[m365 12.1.0](https://github.com/pnp/cli-microsoft365/releases/tag/v12.1.0),
[Telethon 1.46.0](https://pypi.org/project/Telethon/1.46.0/) and
[PyYAML 6.0.5](https://pypi.org/project/PyYAML/6.0.5/). Use Python 3.10+
for that PyYAML release. The system adapter has its own Python requirement.
See [the interface checks](tests/README.md#local-provider-tools) for
coverage. Future registry results do not establish command compatibility.

### Prepare an outbound message

From v0.1.5, `achan` routes Gmail and Outlook drafts and sends, Teams chat
messages and Telegram messages and owner notifications through achan.
No operator adapter is installed or enabled automatically. The
[reference adapter](adapters/README.md) is a separate archive resource.
The [outbox guide](skills/achan-send/references/outbox.md) specifies the
private input format and the [transport contract](docs/io-transports.md#external-submission)
covers account selection, approval and recovery.

```sh
achan io describe mso --operation mail.send --json
achan outbox stage report.pdf --as final.pdf --json
achan outbox compose sample.json --json < private-request.json
achan prepare sample.json --json
achan settlement sample.json --json
```

These commands do not contact recipients. Only a separately signed v2 plan
can use `send --external --fingerprint`. A provider accepting the request
is a submission. Treat an interruption, unknown outcome or missing evidence
after intent as a hold. Never resubmit it under another ID. Default
simulation, fixture runs, Kakao verified queues and external submission
are distinct. MCP has no authority to prepare, approve or submit.

### Rehearse a filing

From the root of an isolated synthetic workspace, for example a temporary
directory with the [sample settings](tests/fixtures/workspace.config.yaml)
and two synthetic files, inspect a batch before changing its state.

```sh
achan drop scan --channel incoming --json
achan drop import note.txt --channel incoming --file attachment=table.csv --json
achan item list --channel incoming --limit 50 --json
achan item check "$id" --json
achan item plan "$id" --json
```

Use the pending ID returned by the list. A missing summary or route holds
the item until a proposal is available. See the [proposal format](skills/achan-triage/references/proposal.md).
Each supporting file uses a separate `--file ROLE=PATH`. The maximum is 63.
`item list` returns `truncated` and `next_offset` for the next page with `--offset`.

`drop scan` reports each channel's waiting file count without file names.
Without `--channel` it lists at most 100 channels and sets `truncated` when it
leaves some out. Read one of those with `--channel`.
`blocked` is the part of `count` that needs a rename before import, for
example a file with a colon in its name. These files keep the channel
available. A failed scan reports null counts for the affected channels
and exits unsuccessfully. A folder with such a name also makes its channel
unavailable, so rename the folder and scan again.

Use `achan drop scan --list --json` to see `files` with a workspace-relative
`path` and a `state` of `waiting` or `blocked`. Blocked files come first, and
each group is sorted by path. The list shows up to 200 files per channel. `files_truncated` indicates more files, and both counts
cover the full channel. Rename blocked files before import and scan again.
Cleanup still refuses unsupported names.

A residual is a candidate without a matching full SHA-256. Check duplicates
before import. The scan uses recorded hashes, including nested attachments.
For older entries without a full hash, it streams the available item-local raw
file in bounded chunks. It never opens a filed destination. The `evidence` object
reports counts of missing, empty and partial terminal manifests, files hashed
from raw bytes and files without verifiable hashes. Gaps can leave an old copy
in the residual count. They never grant permission to remove a file.
Terminal history supports absent or blank manifests and two older layouts
without a dedupe key (identified entries or entries with a received stamp).
Other unsupported layouts, invalid active records, malformed YAML, mismatched
IDs and unsafe paths keep the shared count unavailable. Scan writes nothing.

`drop scan` and `drop import` also read Maru's `rejected/` beside the inbox
root. They check items directly there and one level down in configured
channel folders. They recognize `-copy` and `-copy-N` at the end of an ID
or before its last dot. Folders there without a manifest do not add to
`missing_manifests`. Readable manifests with another schema are ignored.
A link or broken manifest there makes scan counts unavailable and can
block an import. Cleanup never reads this location.

`plan` writes nothing. Show its source, destination and exact names to the
person. If a target exists, `rename_proposed` lists the occupied names and
the first available alternatives, for example `note-copy.txt` or
`note-copy-2.txt`. Get fresh approval on the new preview. A fingerprint
proves that inputs match a preview. It cannot prove consent.

Originals in one folder below the raw directory keep that folder at the
destination. The folder appears complete or not at all. It is never merged
into an existing one. An occupied name gives a proposal such as
`attachments-copy`. A second folder level is refused with `nested_too_deep`.

Only after a person approves that exact preview, in a marked synthetic copy
or [an inbox the owner opened](#file-in-a-real-inbox),
can `achan item apply "$id" --fingerprint "$fingerprint" --json` publish
verified copies, move the item to done and append one route receipt.
After interruption, inspect the saved plan. Keep published files and use
only the original approved fingerprint to resume. Unresolved changes stay
on hold. Desktop review and unattended runs must never apply a plan.

`achan item cleanup --json` previews a separate batch. After a separate
decision, `achan item cleanup --fingerprint "$cleanup_fingerprint" --json`
moves matching drop copies to a recoverable directory in the synthetic
state tree. No system trash or permanent deletion is involved.
Overlapping drop roots, including canonically equivalent Unicode spellings,
leave affected scan counts unavailable and block cleanup.
If a move fails, `cleanup_incomplete` reports the recovery directory in
`trash`, the number of confirmed moves and the path being processed.
A failed sync may follow a successful move. Check both locations,
then get a fresh preview and approval for the remaining copies.
Keep the workspace stable and use only one writer. See
[offline checks](tests/README.md#channel-skills-and-filing) for the fixture
marker, tests and comparison limits.

### File in a real inbox

Live filing is off unless `workspace.config.yaml` turns it on.

```yaml
inbox:
  filing: live
```

An absent key, `off` or any other value leaves it off, and `item apply`
answers `synthetic_required` without a write. A workspace that has both the
synthetic marker and `live` is refused with `switch_conflict`. The key opens
the workspace for filing. It never approves an item, so each plan still
needs a person's decision on its fingerprint. `item cleanup --fingerprint`
still needs the marked copy.

Turn it on only when the owner has approved the start and every other tool
that files items or writes the receipt ledger calls achan, takes
[`_state/achan.lock`](docs/filing-lock.md) or has stopped. Before that, run
`achan doctor --json` and write down `filing.foreign_routes.total`.

- **Turn it off.** Change the key to `off`. A running filing stops before its
  next publish. A plan is bound to the whole settings file, so earlier
  previews are no longer valid. An unfinished filing resumes with its approved
  fingerprint once the settings have their earlier content again.
- **Claims.** Another tool holds an item with a JSON file whose `item_id`
  names it, in `inbox.paths.claims` or in `route-claims` next to the receipt
  ledger. `item check`, `item plan` and `item apply` answer `claimed` while
  the file exists. If a claim cannot be read safely, every filing answers
  `claims_unreadable`.
- **Report.** `achan doctor` shows the switch (`off`, `live`, `unknown` for an
  unsupported value or `conflict`), the number of unfinished filings and the
  `route` rows achan did not write, in total and after the first row by achan.
  A growing number means that another writer is still active. Turn filing off
  and find it. The counts do not change the exit code. A count that cannot be
  read is null.

## Discover IO providers

Use v0.1.3 or later for [provider discovery](https://github.com/STAIxBWLB/agent-channels/issues/42).
Discovery reads local configuration. In a
[marked synthetic Kakao copy](tests/README.md#offline-kakao-relay-copy),
the Kakao describe and doctor commands also read the recorded relay
status and room list.
These commands never open an auth cache, run a configured command, start
a relay or update the inbox.

```sh
achan --workspace samples io list --json
achan --workspace samples io describe mso --json
achan --workspace samples io describe kakao --json
achan --workspace samples doctor --provider kakao --json
```

Use `gws`, `mso`, `telegram` or `kakao` exactly. Omit `--json` for a table.
`list` and `describe` succeed when discovery succeeds, including for disabled
providers. Outside a marked copy, provider diagnostics return 1 until
readiness can be verified.
The inbox-only `doctor` and `doctor --receipts --json` modes remain separate.

In a marked copy, `io describe kakao` and `doctor --provider kakao` use
`replay.state` and `replay.runnable` to show whether local collection can run.
The doctor exits 0 for the supplied fixture. Heartbeat age describes the
recording and does not block local replay. Live operations still have
`authorized: false` and `runnable: false`. Use `io kakao compare` for a
read-only check against the reference. Use `io kakao collect` to write
the local index and checkpoint.

For example, use this synthetic `workspace.config.yaml` to inspect `mso`.

```yaml
io:
  providers:
    mso:
      skill: io-mso
      enabled: true
      capabilities: [mail.read, mail.send]
      granted_scopes: [Mail.ReadBasic]
```

Here `mail.send` is declared and reports `missing_scope`. `mail.read` reports
`readiness_unknown`. Discovery accepts an optional list of scope names as
negative evidence only. It cannot verify an account, consent or resource
access. A scope hint is checked against every `required_scopes` entry
and at least one alternative in a nonempty `any_of_scopes` list.
An inferred scope is marked `inferred_scopes`. No configuration makes
discovery or the default replay run a provider program. The exception is
explicit: `io read`, `collect` or `compare --source` with `--bound` runs
the program that the operator bound in a marked copy, a `fixture` or a
`provider-command`. Release v0.1.3 answers `unsupported_runtime` for a
`provider-command`, which needs v0.1.4 or later. A live read needs
its own approval. See [Opt-in transports](docs/io-transports.md).

- Each missing top-level section falls back to the same key in
  `_meta/config/io.yaml`, `_meta/config/inbox.yaml` or
  `_meta/config/channels.yaml`. A present primary section replaces the
  whole split section, including when empty or null. Reports identify the
  source of each section. Keep these files regular, stable and at most
  2 MiB each. The primary file is required. An empty mapping is sufficient.
- `inbox.channels` contributes a count of channels bound to the provider.
  `channels.managed` contributes a count of enabled surfaces for automatic
  collection only. Teams maps to `mso` and Google Chat to `gws`. Neither
  count grants access. Explicit reads and sending require their own checks.
- `missing_config`, `disabled`, `invalid_alias`, `not_declared`, `delegated`
  and `unsupported` distinguish configuration and ownership decisions.
  Unknown capability names contribute only to `unknown_capabilities`.
  The `origin` field separates skill operations from configured extensions.
  A broad `tasks.write` declaration cannot authorize individual task changes.
- For local collection, enable `io.providers.kakao`, set a nonempty
  `relay_root` and declare `message.scan` in `capabilities`. The fixture
  uses `relay_root: bus`. Replay always reads the copy's fixed `bus/`
  directory regardless of the configured path.
- Names are case-sensitive. The only accepted alternative spellings are
  `gmail.attachment.download` for `gmail.attachment_download`,
  `drive.metadata.read` for `drive.metadata`, `calendar.search` for
  `calendar.event.search`, `relay.status` for `relay.health` and
  `rooms.list` for `room.list`. A configured `aliases` map may only repeat
  these provider-local pairs. A skill name must match its provider.

Rust callers can use `Workspace::io_registry`, `Provider::parse` and
`Registry::resolve` without opening an intake workspace. Unknown operations
resolve to `None`. See the [fixture guide](tests/README.md#provider-discovery)
for the offline coverage.

The implementation plan covers [comparison](https://github.com/STAIxBWLB/agent-channels/issues/25)
and [simulated delivery](https://github.com/STAIxBWLB/agent-channels/issues/26),
then [Kakao reads](https://github.com/STAIxBWLB/agent-channels/issues/44),
[other provider reads](https://github.com/STAIxBWLB/agent-channels/issues/45),
[the dedicated relay](https://github.com/STAIxBWLB/agent-channels/issues/46),
[verified writes](https://github.com/STAIxBWLB/agent-channels/issues/47) and
[rollback rehearsal](https://github.com/STAIxBWLB/agent-channels/issues/48).

## Replay recorded provider reads

Use v0.1.3 or later and a private copy of the
[synthetic fixtures](tests/README.md#recorded-provider-reads) for Google
Workspace, Microsoft 365 and Telegram. Only a marked `.achan-read` copy
can run these commands. The CLI replays pages through a bounded child
process of the same executable. It never launches `gws_binary`, the
configured Microsoft `command` or the Telegram skill environment. The
helper reads only the supplied page and cannot log in or contact a provider.

- `compare --source gws-drive-download` checks a recording against its
  independent reference without writing.
- `io read gws drive.download --source gws-drive-download` saves a private
  artifact and returns a handle without moving the collection cursor.
- `collect gws` replays the managed sources for that channel. Use
  `collect all` for every configured channel in the copy.
- `stage <handle>` rechecks the grant and saved bytes, then imports just
  that selection into the local inbox. A replay keeps the original receipt.

## Channel status

Run `achan --workspace samples status --channels --json` to see pending
items, receipt rows and cursor rows as counts for each configured channel.
Channels with no activity have zero counts. Rows without a configured
channel still count toward the totals in `achan status`. The latest valid
RFC 3339 cursor `last_run_at` is shown in UTC, or as `null` if unavailable.
The report omits item IDs, message text, paths and account details.

Release archives from v0.1.1 include `console/plugin.ts`. The optional step
in the [standalone example](#standalone-from-a-release) installs it at
`$HOME/.local/bin/console/plugin.ts`, where it finds the CLI at `../achan`.
To [register the plugin](https://github.com/STAIxBWLB/agent-console/blob/main/README.md#writing-a-plugin)
manually, create `$AGENTHUB_HOME/console/plugins/achan.json` (default home
`~/.agenthub`). Use mode `0700` for the `plugins` directory. Set `api` to `1`,
`tool` to `achan`, `module` to the absolute path of `plugin.ts` and `sha256`
to the digest of that file.

Then name the workspace that the panel reads and restart the console:

- With Agent Console 0.4.5 or later and achan 0.1.12 or later, create
  `$AGENTHUB_HOME/console/workspaces/achan.json` with
  `{ "api": 1, "workspace": "/absolute/path/to/workspace" }`. Use mode `0700`
  for the `workspaces` directory. A valid file goes before `ACHAN_WORKSPACE`.
  If the file is invalid or names a workspace that is missing when the console
  starts, the panel uses `ACHAN_WORKSPACE` if it is set, and `acon plugins`
  names the problem. It reports nothing when the file or the `workspaces`
  directory does not exist. Unset the variable when you switch to the file.
- With an older version of either, export `ACHAN_WORKSPACE` as the absolute path
  of the workspace before starting Agent Console.

Rerunning the standalone example with the plugin line uncommented overwrites
`plugin.ts`. After each upgrade, recompute its SHA-256 and update `sha256`
in `achan.json`. Agent Console refuses to load the module if the hashes differ.
If the console already loaded the previous plugin, restart `acon` after the
update. It cannot load a changed module from the same path twice.

The read-only **Channels** panel runs the packaged CLI on each console
snapshot. It accepts no workspace override from the browser and does not show
the path of the workspace. Keep the
workspace and its links stable during reads. The panel has no import or
delivery actions.

## Read-only MCP

Start `achan --workspace samples mcp` from a client that speaks MCP over
stdio. The workspace defaults to the launch directory. Requests cannot
change it. The server reads one JSON-RPC message per line (up to 1 MiB
excluding LF or CRLF) and writes only protocol messages to stdout.

| Tool | Arguments | Result |
| --- | --- | --- |
| `achan_status` | None | Counts of pending items, receipts and cursors |
| `achan_pending` | None | Count and sorted pending item IDs |
| `achan_inspect` | `path` | The metadata report from `sanitize inspect` |
| `achan_doctor` | None | Inbox and terminal evidence check |
| `achan_item_check` | `id` | Proposal readiness and problem codes |
| `achan_item_plan` | `id` | Filing status, rename and conflict counts. No paths or fingerprint |

Status and pending queries use the workspace inbox configuration and
return no item text. Both require an intake or ingest receipt for every
pending item. If one is missing and a writer lock exists, both retry once
under a shared lock before reporting a tool error. Inspection requires a
workspace-relative file path.
Absolute paths, parent traversal and symlinks are refused. Use a workspace
you control and keep its directories and links stable during reads.
The server cannot import, strip, prepare delivery copies, approve or send.

## Signed owner requests

Use `request intake` to
record a signed request or `request status` to answer a signed query once.
Both commands run locally and require an explicit invocation. Neither
executes request text, approves or sends a message, or admits an item.

To enable both commands, add this block under the existing `inbox` mapping in
`workspace.config.yaml` (shown with its parent).

```yaml
inbox:
  owner_requests:
    identity: test-owner
    allowed_signers: trust/allowed_signers
```

Use a single principal made of ASCII letters, digits or `@._+-`. Put the
owner's public key under that principal in an
[OpenSSH allowed signers file](https://man.openbsd.org/ssh-keygen#ALLOWED_SIGNERS)
relative to the workspace, outside the inbox. Use a trusted `ssh-keygen`
on `PATH` with `-Y verify` support. Protect the config, signer list, state
directory and system clock. Keep directories and links stable during intake.

Enabling `inbox.owner_requests` makes these checks apply to the entire
workspace. Every channel's `drop_paths` entry must be workspace-relative,
resolved from the configured inbox root, with no parent traversal or
symlinked components. Keep drops separate from `requests/`, state, the
pending queue and all terminal paths (done, failed, duplicate and rejected).
Use only ASCII characters in the part of `inbox.root` below the workspace
root and in the configured drop, state, pending and terminal paths. The
same rule applies to `inbox.paths.receipts`, `inbox.paths.cursors` and
`inbox.owner_requests.allowed_signers`. These checks keep Unicode
aliases out of path comparisons on case-insensitive filesystems. The
restriction does not apply to the workspace name, item text or filenames
within a drop.
An overlap in either direction blocks workspace loading, including imports
and status checks. Run `achan doctor` locally to identify the channel and
zero-based entry to correct, for example `inbox.channels.incoming.drop_paths[0]`.
Signed status queries omit the channel name even on errors.

Place `sample.json` and its detached signature `sample.json.sig` directly
under `requests/` in the configured inbox root. Keep this directory separate
from drops and writable only by trusted producers. Supply just the JSON
filename to the CLI. Both inputs must be regular files without symlinks
or, on Unix, additional hard links. Limits are 1 MiB for JSON and 64 KiB
for the signature.

Use a fresh ID and current times in this example. All fields are required
exactly once. The fingerprint is `sha256:` followed by the lowercase hex
digest of the UTF-8 content string. Sign the entire file, including any
final newline, with `ssh-keygen -Y sign` in namespace `achan-owner-request`.

```json
{
  "schema": "owner-request/v1",
  "id": "sample-001",
  "identity": "test-owner",
  "created_at": "2026-01-01T12:00:00Z",
  "expires_at": "2026-01-01T12:05:00Z",
  "forwarded": false,
  "edited": false,
  "content": "sample",
  "fingerprint": "sha256:af2bdbe1aa9b6ec1e2ade1d694f41fc71a831d0268e9891562113d8a62add1bf"
}
```

Times use RFC 3339. Creation may be at most 30 seconds ahead. Expiry
must be later than creation and at most **1 hour (3600 seconds)** after it.
A longer lifetime returns `lifetime_too_long`. The clock skew allowance
does not extend this limit. A request that expires before or at commit
returns `expired`. The configured principal must match the signed identity
and verify the exact file bytes.
Sender names and local process markers grant no access. Either flag set
to true blocks intake. A signature cannot distinguish the first arrival
of a byte-for-byte copy of a valid signed pair from the original.

Run `achan --workspace samples request intake sample.json --json` to record
the example. Success returns `{"ok":true,"outcome":"recorded"}` (exit 0).
Under the workspace lock, both commands record the SHA-256 hash of the
signed ID, content fingerprint and recording time in `owner-requests.jsonl` under the state
directory (default `_state/`). Preserve this history. Deleting it or restoring
an older copy can allow replays until expiry. The same ID is refused even
after renaming or signing again. A fresh signed ID may carry the same
content. Refusals return `ok: false`, a reason and guidance (exit 1).
Missing workspaces, missing `workspace.config.yaml` and invalid settings
return `configuration`. Other workspace read failures return `io`.
For an I/O error, check the ledger before retrying because the replacement
may already have happened.

### Query inbox status once

Use the same request format with a fresh ID and times. Set `content` to the
exact string `status` and `fingerprint` to
`sha256:073c1634c496cdb649d1afe0a312bbb4b7e1741b271542e4a436c3b8824b1761`.
Sign `query.json` and place it and `query.json.sig` under `requests/`.
Run `achan --workspace samples request status query.json --json`.
The signed content selects the operation. Intake refuses the reserved
string, and status refuses all other content, including case changes,
extra whitespace and selectors. A mismatch leaves the ID unused.

The answer contains the queue state and totals for pending items, receipt
rows and cursor rows. For example, a queue with one pending item might return
`{"state":"pending","counts":{"pending":1,"receipts":2,"cursors":1}}`.
A queue with no pending items has state `empty`. If the inbox cannot be
verified, the only result is `{"state":"unavailable"}`. Check the workspace
with `achan doctor` before signing another query. All three states are
answers (exit 0). The ID is consumed before inspection, even when counts
are unavailable. JSON and human answers omit item text, IDs, channel names,
paths and timestamps.

## Shadow classification report

From v0.1.3, compare labels from an
external decision tool with the routing recorded in receipts.

```sh
achan --workspace samples classify report \
  --since 2027-01-04T00:00:00Z --until 2027-01-11T00:00:00Z --json
```

The external tool appends one object per line to `shadow-labels.jsonl` in the
inbox state directory (default `_state/`). `achan` only reads this file. All
four fields are required, and any other field refuses the report. The file must
be a regular file without symlinks or, on Unix, additional hard links, at most
64 MiB. Do not use its name for `paths.receipts` or `paths.cursors`.

```json
{"schema":"inbox-shadow-label/v1","item_id":"sample-item","label":"info","at":"2027-01-04T09:00:00+09:00"}
```

The labels are `action`, `schedule`, `info` and `noise`. Any other value counts
as outside the set and never as agreement. The reference is the
`classification` on the latest `route`, `close` or `reject` receipt for the
item before `--until`. The period includes `--since` and excludes `--until`.
A label must be earlier than that receipt. The external tool must not copy its
label from the route proposal, because agreement would then mean nothing.

| Count | Meaning |
| --- | --- |
| `labels.<label>` | Compared items with that `shadow` label, that `reference`, or both (`agreed`) |
| `compared`, `agreed` | Items with one earlier label, and those where it equals the reference |
| `outside_shadow`, `outside_reference` | Compared items with a value outside the four labels |
| `unlabelled` | Routed items without a label |
| `late` | Routed items whose labels are all at or after the receipt |
| `conflicting` | Routed items whose earlier labels disagree |
| `unrouted` | Items labelled in the period without a reference before its end |
| `undated` | Reference receipts without a valid `ts`, over the whole log |

The report never contains item IDs, item text, paths or other label values.
It never changes routing, delivery or inbox state.

`live` is `false` until an owner record names the report. After reviewing the
counts, sign an [owner request](#signed-owner-requests) whose content is
`classify live ` followed by the report `id`, and record it with
`request intake`. The report must cover at least seven days, have ended and
have a compared item. If a count changes, the `id` changes and `live` returns
to `false`. No command uses `live` yet.

## Offline OCR on macOS

Build with Xcode Command Line Tools (including Swift) for macOS 13 or later.
The installed binary uses PDFKit and Apple Vision locally. Other platforms can
build the CLI and show OCR help. Running OCR there returns an unsupported error.

Use a workspace-relative PDF, PNG or JPEG in an isolated directory. No inbox
configuration is needed. See the [synthetic OCR guide](tests/fixtures/ocr/README.md)
for sample inputs.

```sh
achan --workspace samples ocr mixed.pdf --pages 1-2 --lang en-US --json
achan --workspace samples ocr scan.png --clip 1:0.5-1
```

The report gives counts and a new private directory relative to the workspace.
Open `draft.ocr.md` for grouped rows, `draft.ocr.jsonl` for the line records and
`crops/` for review images. Clip mode writes just the requested PNG. Use
`achan help ocr` for page, language and confidence options.

## Offline metadata inspection

Use relative paths inside an isolated workspace. Inspect first. To clean a copy,
choose a new filename of the same format in an existing directory.
Keep the workspace under your control. Another process must not replace
directories or links during publication. The path checks and writer lock
cannot protect against concurrent directory swaps.

```sh
achan --workspace samples sanitize inspect source.docx --json
achan --workspace samples sanitize strip source.docx -o copy.docx --json
achan --workspace samples sanitize inspect copy.docx --json
```

**Most files saved by desktop Office applications are still refused.**
Broader support is tracked in [#17](https://github.com/STAIxBWLB/agent-channels/issues/17).

The `doc-sanitize-report-v1` report gives field names and counts.
`container_data` counts data discarded when rebuilding a file, such as
ZIP comments, extra fields, gaps between records, PDF comments outside
streams and strings, and previous PDF revisions. This makes the input
non-clean and allows a verified copy when there are no refusals. An
unrecognized component that would remain gives `unchecked` and blocks the copy.

`clean` means the policy recognized every component and found no metadata
fields or refusals. A successful `strip` reports the changes in `removed`
after reopening the copy. Review content separately. This command does
not anonymize text or authorize delivery.

PDF, DOCX, PPTX, XLSX, JPEG and PNG run locally. HWP and HWPX require
`ahwp` with verified metadata-only redaction. ZIP supports inspection only.

For a PDF, use `achan sanitize inspect source.pdf` followed by
`achan sanitize strip source.pdf -o copy.pdf`. The reader supports object
streams, cross-reference streams and indirect stream lengths. The copy
has a fixed header, one classic cross-reference table and no previous
revisions, trailer Info, ID or XMP metadata.

Both classic and compressed PDF aliases must point directly to an existing
non-alias object. A compressed alias also needs its target in the same
revision. The writer redirects references to the target and omits the alias.
Chains, cycles and missing targets block copying. Classic alias failures
use `pdf_structure`. Failures involving a compressed alias use `object_stream`.
For either case, re-export the PDF with direct references to valid targets,
then run `achan sanitize inspect` on the new file.

Review page content separately.
Forms, layers, non-link annotations, `PieceInfo` and hybrid references
block copying.
See the [coverage and refusal rules](tests/README.md#c3a-metadata-checks).
