# Review

The invariants below come from issues #1 (umbrella) and #2 (C1). A later phase spec adds its own acceptance criteria.

- Compare the complete diff with the phase spec issue it implements. Name each acceptance criterion the PR claims and the test that proves it.
- Important: a legacy row, its order, an item ID, a nonstandard event or a cursor lost or changed on read or round trip.
- Important: an interrupted, repeated or concurrent import that leaves more than one item or intake receipt, or an item already settled in a terminal directory staged again.
- Important: a manifest, receipt or cursor written in a form the `inbox-item/v1`, `inbox-receipt/v1` or `sync-cursor/v1` consumers cannot read.
- Important: a write outside the workspace lock, through a symlink or path traversal, or from a diagnostic command.
- Important: message bodies, secrets or source text in console output, errors or logs.
- Important: an approval or send that an agent or MCP call can perform, one not bound to the prepared fingerprint, or a delivery that skips quiet hours, the metadata check or the configured CC.
- Important: real messages, accounts, hostnames or person names in fixtures, code or documents.
- Error messages: a new or changed error names the cause and the next step. Where a path, ID or secret must stay out, it names the cause class and how to check it.
- Check that tests run offline on synthetic fixtures and that each claimed criterion has a deterministic test.
- Do not report: formatting `rustfmt` enforces, naming preferences, `ponytail:` comments that state their ceiling and upgrade path, generated `Cargo.lock`. At most five nits.
