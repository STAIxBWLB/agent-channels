# Opt-in transports

v0.1.5 adds [external submission](#external-submission) through
a third, separately gated runtime kind, `provider-send`. Release
v0.1.3 supports only `fixture`. A `provider-command` needs v0.1.4 or later and is
`unsupported_runtime` before that. No live
provider has been contacted or verified through this path. The checks use only
synthetic programs. A live read still needs its own approval, as stage 2 of
[relay-takeover.md](relay-takeover.md) says.

By default `achan` starts no provider program. `io read`, `collect` and
`compare --source` replay recorded pages. Adding `--bound` selects the program
named in `operator/transports.json`, inside the same marked `.achan-read` copy. A
binding never replaces a grant. Capabilities, scopes and the exact resource grant
are still checked, before each page and before results are saved. `collect` also
checks the managed selection and its exclusions. An explicit `io read` or
`compare --source` names its source, so it needs the resource grant alone.

## Binding

```json
{
  "schema": "achan-transports/v1",
  "transports": [{
    "provider": "gws",
    "account": "sample",
    "operation": "drive.download",
    "enabled": true,
    "program": "fixture",
    "sha256": "<SHA-256 of operator/transports/fixture>",
    "runtime": {
      "kind": "fixture",
      "os": "macos",
      "arch": "aarch64",
      "protocol": "achan-transport/v1",
      "helper": null
    }
  }]
}
```

- Each row covers one provider, account and operation, and never implies another.
  Exactly one enabled row may match. Duplicate enabled rows invalidate the file.
- The file sits with the operator's delivery policy, outside the inbox and request
  directories. Links are refused. It is limited to 1 MiB.
- `program` is a file name directly inside `operator/transports/`. Links are
  refused. The path is never searched for provider tools.
- `kind` is `fixture`, read-only `provider-command` or outbound `provider-send`.
- `os` and `arch` must match the running `achan` build. Unix only.
- Telegram requires `"helper": "telegram-helper/v1"`. Others require null.
- The program must be a script whose first line is exactly `#!/bin/sh`. Everything
  else, native executables included, is refused before launch, because the system
  can hand a file it cannot start to a shell.
- Read and write rows can coexist. Each uses the exact catalog operation name.
  Unknown operations, aliases and direct Kakao rows invalidate the whole file
  even when disabled. So does a write, send or notification row of the kind
  `provider-command`, which also stops bound delivery. Kakao keeps its separate verified queue.

Read commands report the following binding errors.

| Error | Meaning |
| --- | --- |
| `unbound` | No enabled row, or the program is missing |
| `unsupported_runtime` | Kind, platform, protocol, helper or program format does not match |
| `program_digest` | The program differs from its recorded SHA-256 |
| `binding_changed` | The binding was replaced during the command |

A malformed file reports `invalid`, and an unreadable or linked one `unsafe`.
All are refused with zero launches when found before a read. If a binding
is withdrawn or replaced while its program runs, even by another valid one, the
result is discarded. One command keeps the binding it first resolved.

## Provider commands

The kind `provider-command` is for read and import operations. The bound
program is an adapter: a small reviewed script that reads the request, starts the
real provider command and writes the page. `achan` builds no provider command
line, and the stock commands do not speak this protocol. Everything on this page
applies to both kinds except these two points.

| | `fixture` | `provider-command` |
| --- | --- | --- |
| Environment | empty | `HOME`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin` and `LC_ALL=C` |
| Time for one page | 5 seconds | 30 seconds |

- `HOME` is taken from the caller and must be an absolute path. Without it the
  binding reports `unsupported_runtime`, and the message names `HOME`.
- Name the provider command and its interpreter by absolute path in the adapter.
  Commands outside the system `PATH` are not found otherwise.
- The digest pins those paths, not the bytes of the command behind them. An
  upgrade of the command does not change the digest. Record its version with the
  evidence of a live read.
- Credentials stay with the provider command. Never put one in the adapter, the
  binding or a page. `achan` never logs in.

## External submission

From v0.1.5, this feature is available but disabled until an operator separately enables a
reviewed route. The CLI does not install a provider or obtain credentials.
A workspace is trusted local operator storage. Keep its settings, signers,
transport directory, delivery state and provider profiles inaccessible to
untrusted writers. The lock serializes achan processes. It cannot coordinate
an old sender or a second workspace. Settle outstanding IDs and stop any
prior writer before a separately authorized cutover.

### Operator contract

- Require one exact capability in `io.providers` and one direct, enabled
  and granted rule in the [v2 delivery policy](../tests/README.md#named-write-simulations).
  Use the exact provider, account, operation, ordered targets, scopes and
  optional `bcc` array. Mail CC must equal the operator's `required_cc`.
  An owner notification additionally requires the single `owner_target`.
  The policy's existing `response` field is simulation data only.
- A regular owner-only `operator/external.enabled` file must contain exactly
  `achan-external/v1` followed by LF. A fixture marker cannot opt in.
  The operator supplies one binding of kind `provider-send` in the format
  above. The program is pinned by SHA-256 and has the same limited environment
  and timeout as a provider read. Only a Telegram binding uses the helper
  discriminator. No other runtime may serve this request.
- The allowed names are `gmail.draft`, `gmail.send`, `mail.draft`, `mail.send`,
  `teams.chat.send`, `message.send` (Telegram only) and `bot.notify`.
  Every other operation is outside this adapter. Keep Kakao on its own queue.
  See the [reference adapter](../adapters/README.md) for resource limits
  and profile requirements. Its copy in the archive is inert. Only an operator
  can provision a binding and independently verify the approved identity.
- Use a local Unix host with the system OpenSSH verifier in `/usr/bin`.
  Neither the skills nor the adapter sign approvals.

### One operation

1. `achan outbox stage SOURCE [--as NAME]` inspects a private snapshot of
   a clean attachment. The copy and its receipt use `delivery/files` and
   `delivery/staged`. An exact repeat reuses the copy. No overwrites.
2. `achan outbox compose FILE.json` accepts the [v2 request](../skills/achan-send/references/outbox.md)
   on private stdin (1 MiB maximum). This creates only a local draft in
   `delivery/requests`. Keep its unique operation ID for all inquiries.
3. `achan prepare FILE.json` checks the policy, attachment reports and
   binding without invoking the program. Review the private request,
   attachments and resulting fingerprint before the separate human
   signature. The fingerprint commits to the external options, operator
   binding, launch environment, workspace location and configuration in
   addition to the existing plan fields. A moved workspace needs a new review.
4. After separate human approval, only
   `achan send FILE.json --external --fingerprint APPROVED` may submit.
   The same [detached approval](../tests/README.md#signed-approval-and-simulated-delivery)
   format and 15-minute ceiling apply. A launch rechecks approval, expiry,
   quiet hours, settings, files and binding after recording intent.
   Neither plain send nor a fixture can initiate an external submission.
5. Use `achan settlement FILE.json --json` after any interruption.
   An external attempt exposes a separate `submission` field. Complete
   matching local records yield `submitted` or `rejected`. Unknown attempts
   remain held. The local reply is unsigned and `outcome` stays null.
   Even a provider acceptance does not prove delivery. A repeated operation
   reconciles its saved evidence without contacting the provider again.
   Never retry an uncertain effect or switch to another sender.

The program receives `--achan-transport-v1` and the fixture framing below,
with the additional `external` object from the request. A reply must be
one JSON object with schema `achan-provider-result/v1`, the same
`operation_id` and `fingerprint`, and status `submitted`, `rejected` or
`unknown`. An unrecognized, mismatched or missing response is uncertain.
No raw exception or provider payload belongs in a receipt.

## Write and send fixtures

Use `send sample.json --bound` only in an isolated synthetic delivery workspace.
A new bound attempt requires a regular file named `.achan-delivery` in the
workspace root containing exactly `achan-delivery/v1` followed by one LF.
Links and extra bytes are refused. The read marker `.achan-read` grants no
write access. The marker is checked at binding selection, before intent and
again before launch. Preparation, ordinary simulation and replay of existing
evidence require no delivery marker.

Without the flag, `send` retains the existing simulation and verified queue behavior.
The flag selects only a named v2 plan with a matching operator binding. The
signed human approval, grants, recipient rules, attachment checks, expiry and
quiet hours still apply. No program runs during preparation. Before intent,
malformed, duplicate or forbidden rows report `invalid`. Missing or unusable
bindings report `unbound`. After intent, a failed binding recheck holds the
operation. A change after launch cannot undo an attempt.

The fixture receives the same argument and process limits as a read. Its first
stdin line is JSON with schema `achan-transport/v1`, provider, account, operation,
operation_id, fingerprint, adapter, recipients, cc, body and attachments. Each
attachment entry has a name, size in bytes and sha256. The exact inspected
bytes follow the newline in array order. A failed write to stdin holds the
attempt even if the program returns success. Bytes that fit in the pipe can
be written successfully even when the program never reads them.

Return a single JSON object with schema `achan-write-result/v1`, the same
fingerprint and a status matching the signed simulation plan. Only `success`,
`rejected` or `deferred` produces a definite result. Any mismatch, unknown
status, failed input write, timeout, nonzero exit, stderr output or malformed
reply leaves the attempt held. Inspect local evidence before further action.
Reusing the same operation ID checks existing evidence even if the flag or
binding changed. It cannot launch another write after intent.

A bound success or handoff reports the program's reply. It cannot establish
whether an unsandboxed program had external effects. JSON outcome names
(`simulated`, `delegated`, `replayed`) and stored receipts retain their
existing format.

## Read program contract

Each page is one launch of a copy of the verified bytes, in a directory only the
caller can open, with the single
argument `--achan-transport-v1` and the environment of its kind. One JSON line on stdin
holds `schema`, `provider`, `account`, `operation`, `resource`, `team`, `token`,
`since` and `until`. The program writes one `achan-read-page/v1` document to
stdout. The page must repeat the requested identity and token.

A call is limited to the time of its kind, 1 MiB of output and 8 KiB of diagnostics. Any
stderr output fails the call and is never shown. Exit codes 20, 21 and 22 mean
resource denied, session expired and invalid request. There is no retry and no
login. When the program exits or times out, its process group is stopped.

The digest pins the program file only. For a script it does not cover the
interpreter, modules or anything else the script starts. The launched copy lives
in a private temporary directory, which another process of the same user could
still alter before launch. A child that leaves the process group is not stopped.
If `achan` itself is killed or interrupted, the program can keep running in its own
process group, and its private copy can stay in the temporary directory.
A bound program is not sandboxed. Bind only programs you have reviewed.

## Checks

```sh
cargo test --locked --offline -p achan-cli --test cli -- transport:: delivery::bound --test-threads=2
```

The tests write their own shell programs in temporary directories. They cover
every named GWS, Microsoft and Telegram read, import, write, send and notification
operation. They use no network, credentials or installed provider tools.
