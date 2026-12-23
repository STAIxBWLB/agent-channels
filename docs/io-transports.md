# Opt-in read transports

Status: fixture programs only. No live provider has been contacted or verified
through this path. A live runtime kind does not exist yet and needs its own
acceptance under #48.

By default `achan` starts no provider program. `io read`, `collect` and
`compare --source` replay recorded pages. Adding `--bound` selects the program
named in `transports.json`, inside the same marked `.achan-read` copy. A
binding never replaces a grant. Capabilities, scopes, exclusions and the exact
resource grant are still checked, before each page and before results are saved.

## Binding

```json
{
  "schema": "achan-transports/v1",
  "transports": [{
    "provider": "gws",
    "account": "sample",
    "operations": ["drive.download"],
    "enabled": true,
    "program": "fixture",
    "sha256": "<SHA-256 of transports/fixture>",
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

- Exactly one enabled row may match the provider, account and operation.
- `program` is a file name directly inside `transports/`. Links are refused.
- `os` and `arch` must match the running `achan` build. Unix only.
- Telegram requires `"helper": "telegram-helper/v1"`. Others require null.
- Kakao and all writes, sends and notifications have no binding here.

| Error | Meaning |
| --- | --- |
| `unbound` | No enabled row, or the program is missing |
| `unsupported_runtime` | Kind, platform, protocol or helper does not match |
| `program_digest` | The program differs from its recorded SHA-256 |

All three are refused with zero launches when found before a call. If a binding
is withdrawn while its program runs, the result is discarded.

## Program contract

Each page is one launch of a private copy of the verified bytes, with the single
argument `--achan-transport-v1` and an empty environment. One JSON line on stdin
holds `schema`, `provider`, `account`, `operation`, `resource`, `team`, `token`,
`since` and `until`. The program writes one `achan-read-page/v1` document to
stdout. The page must repeat the requested identity and token.

A call is limited to five seconds, 1 MiB of output and 8 KiB of diagnostics. Any
stderr output fails the call and is never shown. Exit codes 20, 21 and 22 mean
resource denied, session expired and invalid request. There is no retry and no
login. When the program exits or times out, its process group is stopped.

The digest pins the program file only. For a script it does not cover the
interpreter or anything else the script starts, and a bound program is not
sandboxed. Bind only programs you have reviewed.

## Checks

```sh
cargo test --locked --offline -p achan-cli --test cli transport:: -- --test-threads=2
```

The tests write their own shell programs in temporary directories. They cover
every GWS, Microsoft and Telegram read and import operation, and use no network,
credentials or installed provider tools.
