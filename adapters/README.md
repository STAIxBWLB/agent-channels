# Reference outbound adapter

`provider-send.sh` implements the seven addressed operations in the
[transport contract](../docs/io-transports.md). The program is opt-in.
It requires a Unix host and Python 3.9 or later at `/usr/bin/python3`.
The launcher uses isolated mode and the standard library only.

The adapter is an operator resource. Keep it outside skill entry points.
Only achan checks the human signature, policy, hashes, quiet hours and
durable intent. Anyone with independent access to the credentials has the
provider's authority. Restrict that access to the trusted operator.
A request, message or skill must never supply a program, service URL or
credential. The adapter has no setup command and performs no token refresh.

## Local identity

For one approved binding the operator pins the entire script by SHA-256.
The launch environment supplies an absolute `HOME`. The existing local
profile must be a regular private JSON file at
`$HOME/.config/achan/provider-send/<provider>/<digest>.json`, where
`digest` is the lowercase SHA-256 hex of the account's exact UTF-8 bytes.
No links are allowed. From the home directory down, directories must
belong to the invoking user and be free of group and other write access.
The provider directory and single-link file must be owner-only.

The profile has just two fields, `account` and `token`. Its account must
match the approved request. The operator is responsible for independently
checking the token's identity and grants before enrollment. Mail calls
address the exact mailbox, and Telegram checks the numeric bot identifier
against the credential prefix. Teams chat posting relies on the identity
attested by the operator for the Graph token. The adapter does not perform
an extra identity lookup. Never store a profile in a repository, skill,
approval record or request.

## Provider contracts

- **Google Workspace** accepts `gmail.draft` and `gmail.send`. The adapter
  encodes a MIME message with the approved audience and attachments as
  [Gmail raw data](https://developers.google.com/workspace/gmail/api/guides/sending).
  It uses separate [draft](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.drafts/create)
  and [send](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/send)
  operations.
- **Microsoft 365** accepts `mail.draft`, `mail.send` and `teams.chat.send`.
  Graph returns a [draft object](https://learn.microsoft.com/en-us/graph/api/user-post-messages?view=graph-rest-1.0)
  for a saved draft, an empty [202 response](https://learn.microsoft.com/en-us/graph/api/user-sendmail?view=graph-rest-1.0)
  for accepted mail, or a [chat message](https://learn.microsoft.com/en-us/graph/api/chat-post-messages?view=graph-rest-1.0)
  for a Teams post. The chat ID must match. Teams supports one text-only chat target.
- **Mail** uses bare ASCII addresses, a mailbox address as the account,
  plain text and the exact To, CC and BCC groups. The conservative address
  syntax accepts letters, digits, dots, underscores, plus and minus signs
  before the domain. No display names, encoded-word subjects, HTML, reply
  threading, resumable uploads or chunking. Provider size limits still apply.
- **Telegram** uses the [Bot API](https://core.telegram.org/bots/api)
  for `message.send` and `bot.notify`. One numeric chat ID receives up to
  4,096 characters or one document with a caption of up to 1,024 characters.
  Silent mode works for both. Link preview control applies only to text.
  The binding and policy distinguish a notification from a general message.

## Result and verification

One request makes at most one HTTPS POST to the fixed provider endpoint.
The client follows no redirects and performs no retries. The response
budget is 1 MiB. Only a matching acknowledgement yields `submitted`.
A recognized refusal yields `rejected`. Missing profiles, timeouts,
ambiguous replies and malformed results remain `unknown`. Preserve the
original operation ID and inspect the evidence. Never infer recipient
delivery from an API acknowledgement.

Run `python3 -IB tests/provider_send.py` from the repository root. The
tests substitute synthetic profiles and mock HTTPS, including malformed
requests, refusal, ambiguous responses and unsafe credentials. No live
credentials, service behavior or enrollment were tested.
