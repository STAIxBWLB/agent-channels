# Desktop review

Prefix progress with one marker for the current phase. Use `[phase:source]`,
`[phase:extract]`, `[phase:summary]`, `[phase:classify]`, `[phase:route]`,
`[phase:review]` or `[phase:error]`. Include leftover counts and unavailable
channels in progress or summary. Finish with exactly one JSON object. Replace
the sample values and include one decision for every selected item.

```json
{
  "schemaVersion": "maru_inbox_review_v1",
  "summary": "<counts by result and remaining uncertainty>",
  "items": [{
    "itemId": "<pending ID>",
    "itemDir": "<workspace-relative item directory>",
    "title": "<title>",
    "channel": "<root channel>",
    "classification": "info",
    "project": null,
    "destination": null,
    "confidence": "low",
    "summaryPreview": "<two or three sentences>",
    "requiresConfirmation": true,
    "recommendedAction": "skip",
    "note": "<supporting evidence or reason to hold>"
  }]
}
```

Use a project ID or null and a workspace-relative subfolder or null. Choose
route, reject, skip or handoff. Keep `requiresConfirmation` true for weak
routes, noise, failed extraction and handoffs. For a failed item use skip,
explain the failure in the preview and note, and leave it pending. Identify
the proposed owner in a handoff. Only the person can decide.
