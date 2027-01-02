# Prepare one proposal

## Extract evidence

Use the configured `inbox.naming` files for the selected inbox-item/v1 item.
Consult its original source names and context. Carry uncertainties through
to the proposal. For each input prefer a native reader.

| Input | Reader | Fallback |
| --- | --- | --- |
| HWP, HWPX | `ahwp cat --format markdown` | Report missing reader |
| XLSX, PPTX | xlsx-toolkit or pptx-toolkit | Report missing toolkit |
| DOCX, TXT, Markdown, CSV | Installed document toolkit or platform reader | Report unsupported format |
| Scans, images | Configured OCR with visual correction | Flag unreadable regions |
| Text PDF, EPUB, MSG, HTML | Installed format reader | `markitdown <file>` for read-only extraction |

If extraction fails or produces no evidence, leave the item pending and report
the failed step. Never manufacture an empty summary or infer dates.

## Write the summary

Use YAML frontmatter and exactly the three body headings below. Keep the
description distinct from the title and 10 to 200 characters. Use existing
MOCs for topics. For a missing description, domain or topics, fill only a
unique evidence-backed value and state its basis. Otherwise offer up to three
ranked choices per field with reasons and continue the batch.

```markdown
---
title: <original title>
description: <one sentence>
source: <relative source or item ID>
received: YYYY-MM-DD
type: <type>
project: <project ID or "-">
domain: <domain>
topics: ["[[<existing MOC>]]"]
keywords: [<keyword>]
entities: []
---

## 요약

<two or three sentences>

## 핵심

- <key fact>

## 실행

- [ ] <supported action>
```

Choose type from regulation, report, plan, proposal, memo, guide, form,
presentation, letter, data, transcript or message. Reserve transcript for a
transcript entering through the inbox. Choose domain from research, projects,
teaching, operations, people or ai-practice. Keep uncertain actions in prose.

When `achan item check` reports `invalid_summary`, read `summary_problems`. It
names every failed part: a field of the frontmatter, `sections` for the three
headings and their text, or `frontmatter` alone when the block is missing,
cannot be read or is not a YAML mapping at the top level, such as a sequence.
Correct all named parts, then run the check again. Other names can appear
after `frontmatter` is corrected.

## Propose a route

Use `ssot.project_registry` and `ssot.registry_scoring`. For a top score below
3, consult `ssot.context_enrichment` and `vmem_search` if enrichment is enabled.
Cite relevant `vault_note` and `relatedMeetings`. Choose a kind-matched
subfolder under `ssot.naming_and_placement` using the project's `tree_map`,
existing numbered subfolders, then the standard category. For ambiguity,
suggest `_incoming/` or leave pending. Never create a directory. Use a
workspace-relative path below the project root with an existing parent.

Propose handoff to meeting-notes for transcripts and meetings. For ideation,
propose originals in the configured memos collection and one idea per file in
the ideation collection's seeds directory. Resolve both from `paths.scratchpad`
and `scratchpad.memos_subdir` or `scratchpad.ideation_subdir`. Leave tasks and
vault notes to their owners. Do not invoke them.

Write the evidence and reasoning in the workspace language, then one block.

```markdown
## Destination (schema)

- destination: <relative subfolder or null>
- project: <project ID or null>
- classification: action
- confidence: medium
- rationale: <evidence and doubts>
- filed_as: <original> -> <slug>
```

Use a single bare class from action, schedule, info, ideation, noise and one
confidence from high, medium, low. Weak scores, ambiguous kinds, noise and
handoffs require low confidence and human review. Use `null` for no destination
or handoff. For any unresolved condition use low confidence and a null
destination. Explain the condition in the rationale.
Never repeat scalar keys. Repeat `filed_as` once per non-ASCII MD, TXT or SVG
name needing an English slug of the form `YYMMDD-type-description[-vX].ext`.
Keep other names by default. A row may rename any type when there is a reason,
with the same extension. Omit unused rename rows. Never overwrite a destination.
Originals in one folder below the raw directory keep that folder. Name such a
file by its path, `filed_as: attachments/<original> -> <slug>`, and the folder
itself without an extension, `filed_as: attachments -> <slug>`. The slug is
always one name. A non-ASCII folder that holds MD, TXT or SVG needs a row too.
Hold an item with a second folder level (`nested_too_deep`).
