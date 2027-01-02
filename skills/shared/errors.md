# Resolve a refusal

Use the workspace's `achan doctor --json` or `achan doctor --provider <provider> --json`
first. Give the person the failed step, stable reason and next action. Treat
`next` as guidance, never shell input. Keep secrets and private content out of logs.

| Evidence | Next step |
| --- | --- |
| Missing or disabled provider, invalid alias or undeclared operation | Ask the operator to check the exact provider key and capability. A skill name cannot grant access. |
| Missing scope | Compare the actual local grants with required scopes and alternatives. Report the missing scope and settings key to the operator. Flag inferred scopes. |
| Access denied with the necessary scopes | Ask the resource owner to verify membership or ACLs. Never log in again or retry on access denial. |
| Independently confirmed expired session | Have the person renew it through the usual login flow. |
| Rate limit | Report the provider's retry window, however short. Hold further calls. |
| Restricted or frozen account | Ask the account's owner to check it in the provider's own app. Never retry or switch accounts. |
| Partial page, truncated list, missing file or unreadable input | Report affected coverage and the last verified position. Leave the cursor unchanged. Unavailable counts stay unknown. |
| Missing command, interpreter or package | Run `achan tools check --provider <provider> --json`. Name the gap and any unchecked packages. Leave provisioning to the operator. |
| `item apply` returns `conflict` | Run `achan item plan` for that item. Only if it reports `unfinished_filing`, stop the other writer, keep the journal and copies, review the saved plan and retry with the same approved fingerprint. If it reports `planned` with the approved fingerprint, look in the state directory for a folder named `.f` and the first eight hexadecimal digits of the SHA-256 of the item ID. The filing did not make it. Keep it, ask its owner and retry after they move it. Otherwise follow "Stale plan, changed inputs or any other conflict". |
| `drop import` reports a conflict and advises repeating the import | Stop the other writer and repeat the same import. If it reports `duplicate`, run `achan doctor --json` before calling the item recovered. If the conflict returns, follow "Stale plan, changed inputs or any other conflict". |
| Stale plan, changed inputs or any other conflict | Compare the recorded state. Obtain a fresh preview, then a new human decision. Never overwrite a destination. |
| Uncertain write or interrupted publication | Preserve the operation ID, existing copies and receipts. Inspect stored evidence with the owner before any further action. |

On an unknown failure stop and report the unresolved step. Never change
providers, runtimes, permissions or routes to get around a refusal.
