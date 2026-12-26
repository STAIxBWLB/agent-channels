# Google Workspace

Use the configured gws_binary or gws. Entries below are command groups.
Check method arguments locally and pass structured parameters as data. Use
the approved mailbox and exact resource. Read one page of at most 25 when
supported, follow page tokens within the requested limit and report omissions.
Scopes are inferred OAuth scope suffixes. Verify actual consent and resource
access. Only the owner workflow may synchronize calendars or tasks.

| Operation | Command or owner | Scope | Basis | Dedupe ID | Page | Stop on |
| --- | --- | --- | --- | --- | --- | --- |
| `gmail.search` | `gws gmail users messages list` | gmail.readonly | inferred | message | 25 | partial page |
| `gmail.thread.read` | `gws gmail users threads get` | gmail.readonly | inferred | message | 1 thread | thread-only key |
| `gmail.read` | `gws gmail users messages get` | gmail.readonly | inferred | message | 1 | missing body |
| `gmail.attachment_download` | `gws gmail users messages attachments get` | gmail.readonly | inferred | message + part | 1 | digest mismatch |
| `gmail.draft` | `gws gmail users drafts create` | gmail.compose | inferred | draft | 1 | send not approved |
| `gmail.send` | `gws gmail users messages send` | gmail.send | inferred | operation | 1 | unknown receipt |
| `gmail.label` | `gws gmail users messages modify` | gmail.modify | inferred | message + label | 1 | label missing |
| `drive.search` | `gws drive files list with q` | drive.readonly | inferred | file | 25 | incomplete search |
| `drive.list` | `gws drive files list` | drive.readonly | inferred | file | 25 | page token |
| `drive.metadata` | `gws drive files get` | drive.metadata.readonly | inferred | file | 1 | access denied |
| `drive.download` | `gws drive files get with alt=media` | drive.readonly | inferred | file + revision | 1 | export required |
| `drive.upload` | `gws drive files create` | drive.file | inferred | operation | 1 | folder denied |
| `drive.share_link` | `gws drive permissions create` | drive.file | inferred | file + grant | 1 | audience mismatch |
| `calendar.event.search` | `gws calendar events list` | calendar.events.readonly | inferred | calendar + event | 25 | time zone mismatch |
| `calendar.event.create` | `gws calendar events insert` | calendar.events | inferred | operation | 1 | invite scope |
| `calendar.event.update` | `gws calendar events patch` | calendar.events | inferred | event + revision | 1 | stale revision |
| `tasks.list` | `gws tasks tasks list` | tasks.readonly | inferred | list + task | 25 | page token |
| `tasks.create` | `gws tasks tasks insert` | tasks | inferred | operation | 1 | managed list |
| `tasks.update` | `gws tasks tasks patch` | tasks | inferred | task + revision | 1 | stale revision |
| `tasks.complete` | `gws tasks tasks patch status completed` | tasks | inferred | task + revision | 1 | managed task |
| `calendar.write` | `delegate calendar sync` | owner | policy | event | 0 | delegated |
| `tasks.write` | `delegate task sync` | owner | policy | task | 0 | delegated |
| `people.contacts.read` | `gws people people connections list` | contacts.readonly | inferred | resource name | 25 | page token |
