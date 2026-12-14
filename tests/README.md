# C1 ledger comparison

Use synthetic data only in this repository and CI. Run the offline tests with
`cargo test --locked --offline --workspace -- --test-threads=2` after dependencies
are available.

## Private pre-cutover check

This separate check requires authorization and a frozen copy. It is outside C1.

- Have the incumbent take one consistent snapshot of configuration, every item
  state, the receipt log and the cursor log. Keep it read-only in private storage
  outside any checkout. Record file counts and digests privately.
- Use an isolated offline runner. Read files directly from the snapshot. Never
  resolve a copied config's absolute paths against a live workspace.
- Feed each manifest to `Manifest::parse` and both logs to `Ledger::parse` with
  their respective log kinds. Write `as_bytes()` only to a separate private tree.
  Compare the relative file set and bytes against the frozen originals.
- Independently compare ordered row counts, item IDs, event spellings (including
  nonstandard events), all fields and each channel's cursor history. Recheck
  source digests. Any parse error, missing file or mismatch blocks cutover.
- Share only aggregate pass/fail counts. Keep originals, differences and
  identifiers private. This comparison does not switch writers.

## Drops first imported without a provider ID

A digest-only record blocks every later provider ID with the same bytes,
even on a different channel or with a different provider. The digest cannot
identify which event supplied the file. The tool has no way to resolve this
ambiguity yet. Check whether the earlier import represents the same event.
If the events differ, keep the source file. This version cannot import it.

When a provider ID is available, supply it on the first import. Distinct
provider events can then carry identical bytes.

## Writer coordination

Run imports only in an isolated workspace. Every writer must hold the same
exclusive lock at `inbox.paths.state/achan.lock` throughout the read and publish
sequence. The importer replaces the receipt log atomically. An independent
append that bypasses the lock can be lost. Keep the incumbent as the only
writer in the live workspace during comparison.

After a process crash, replay the original drop. The importer recognizes
published items and restores a missing receipt. Unpublished temporary copies
can remain in private state storage. Keep those copies private.

## C1A meeting source sessions

Use a synthetic workspace with `workspace.config.yaml` and the same inbox lock
as C1. Run `cargo test --locked --offline -p achan-cli --test meeting` and
`cargo test --locked --offline -p achan-meeting`. The legacy fixture contains
a session, a confirmed revision, immutable original bytes and a correction
example. Tests materialize these in a fresh temporary workspace.

- `achan meeting import note.md` reads a workspace TXT or Markdown file.
  `achan meeting import - --kind transcript` reads UTF-8 from stdin. Each
  import creates a new session and accepts up to 2 MiB.
- `list`, `show <id>`, `path <id>`, `version <id> <version>` and `examples`
  only read. Use `--json` for the full revision, source IDs and SHA-256 values.
- `achan meeting suggest <id>` reads one JSON object from stdin. Supply
  `id`, `sourceId`, `baseRevision`, `baseTextHash`, `before`, `after`, `category`,
  `reason`, `evidence` and `required`. Copy the revision and current source
  text hash from `show`. The passage must occur exactly once.
- The CLI cannot decide or confirm. A trusted human-facing host must provide
  the library's verifier for the exact session, revision and action. The host
  owns authentication. The tests use synthetic verifier callbacks. There is
  no live identity integration or desktop change in this phase.
- `list` skips a session it cannot read and keeps valid ones visible. JSON
  output adds `partial` and an `unreadable` count. Human output adds a
  "Partial scan" section. Names, paths and contents of skipped sessions are
  never printed. A missing workspace or unreadable sessions directory still
  fails. `show`, `path`, `version` and `suggest` stay strict for a damaged
  session. Inspect it privately, restore it from backup or remove it.
- Single writer: the offline CLI takes the inbox lock, but the desktop app does
  not share it. Close the desktop app before `import` or `suggest`. Before
  publishing, the CLI rechecks the stored revision and original hashes and
  refuses a stale write with a conflict, leaving the other revision in place.
  That recheck does not serialize a writer that skips the lock, and a later
  publish by that writer can still overwrite this one. Shared writer
  coordination with the desktop store remains a prerequisite for desktop
  adoption.
- Failure guidance separates workspace access, damaged session state, lock
  contention, a failure before publication (nothing changed) and uncertain
  durability (the update may already be visible but a directory sync failed).
  After a publication failure, fix free space or permissions and retry. After
  a conflict, run `show` again and retry only with the revision and hash it
  reports. After a durability failure, run `list` or `show` first, because an
  import may already have created its session. A rejected suggestion request
  leaves the session unchanged.

## C2A offline OCR

On macOS run `cargo test --locked --offline -p achan-cli --test ocr -- --test-threads=2`.
The test generates [synthetic inputs and reference crops](fixtures/ocr/README.md)
in temporary storage. It runs the CLI with network access denied, checks both
output streams for markers, and compares the saved text, boxes and PNG pixels.
On other platforms the test checks help and refusal without file creation.

- Select one-based pages with comma-separated numbers and inclusive ranges.
  Duplicates run once in document order. A text layer with usable line bounds
  bypasses Vision for that entire page, including any pictures on it.
- ImageIO applies image orientation. PDF rendering targets 300 dpi. Both
  raster paths cap the longer edge at 4096 pixels. Language hints default to
  `ko-KR,en-US` and apply only to Vision.
- Each JSON line gives `page`, `source`, `text`, normalized `x,y,w,h`, confidence
  `conf` rounded to hundredths and up to two alternatives in `alts`.
  Markdown groups cells that share a visual row from left to right.
- A scan line at or below `--flag` (default 0.30) also gives a `crop` path.
  Crops add 1% of the page on each side, clipped at the edges. The two-column
  sample has obscured strokes to exercise the cutoff across model revisions.
  The separate threshold-1 case guarantees coverage even on confident scans.
- Use `--clip PAGE:TOP-BOTTOM` alone for a full-width band. Bounds are fractions
  down from the top of the displayed page. No recognition runs in this mode.
- The standalone writer locks the workspace directory and creates a fresh
  owner-only output directory. It leaves the source and inbox untouched.
  Handled failures remove the run directory. A killed process can leave a
  partial directory, so rely only on paths reported by successful commands.

## C3A metadata checks

Run `cargo test --locked --offline -p achan-cli --test sanitize -- --test-threads=2`
after dependencies are available. The tests generate documents in temporary
directories. Real HWP and HWPX round trips run when `ahwp` is installed
(tested with 2.7.0). A Unix test uses an isolated tool path to simulate missing
support and a failed third check after the candidate was generated.

- `inspect` returns a report even when it finds metadata. Check `clean` and
  `refusals`. An error, missing report or failed check gives no clearance.
  Field keys are fixed categories, including `other_property` for arbitrary
  names. Reports omit paths, member names, values and raw tool output.
- `strip` inspects the input, stages a candidate, then reads and inspects the
  saved bytes. Publication requires clean results, unchanged input bytes and
  a fresh destination. Symlinks, parent traversal and existing files (including
  hard links) are rejected. Unix writers lock the workspace directory. All
  platforms use no-clobber publication. Use a workspace under your control.
- PDF cleaning rewrites the complete file without the old trailer, Info,
  metadata references or unreachable objects. Encrypted files, signatures and
  annotations other than plain links are refused. Attachments and application
  data in `PieceInfo` block publication (`attachments` and `piece_info`).
  DCTDecode JPEG streams go through the raster inspector. A JPEG in a chain
  with additional filters and JPEG 2000 streams (JPXDecode) are `unchecked`.
- See the [OOXML refusal list](#ooxml-refusal-list) for DOCX, XLSX and PPTX.
- Embedded PDF JPEG streams that contain metadata trigger `embedded_metadata`.
  Unreadable JPEGs give `unchecked`.
- JPEG metadata segments and PNG text, time and EXIF chunks are removed without
  re-encoding pixels. Embedded color profiles remain. Removing EXIF orientation
  may change how a viewer displays a photo.
- HWP and HWPX use `ahwp redact --metadata-only --verify`. The tool clears author
  and last saver and masks detected identifiers in free-text properties. Names
  in titles and other values outside that policy can remain. The body and
  previews are outside the check. Verification uses a separate dry run.
- ZIP inspection aggregates supported members without extracting member paths.
  Unsupported members block clearance. ZIP stripping is refused. Inputs and
  total archive expansion each have a 64 MiB limit. Archives allow 2048 entries
  and up to three nested levels.

### OOXML refusal list

For DOCX, XLSX and PPTX, `clean` means no reported metadata fields and no
refusal in the table below. Other hidden fields can remain. Inspection checks
package structure and parses XML. It does not render the document. Invalid
packages, unreadable or encrypted entries and exceeded limits can produce
an error instead of a report. No external target is opened.

| Element, part or condition | Refusal label |
| --- | --- |
| DOCX element with a WordprocessingML `author` attribute (including Strict and alternate prefixes) | `tracked_changes` |
| `ins`, `del`, `delText`, `delInstrText`, `conflictIns`, `conflictDel`, `moveFrom`, `moveTo`, `cellIns`, `cellDel`, `cellMerge`, `trackRevisions`, `revision` | `tracked_changes` |
| `*Change`, `moveFromRange*`, `moveToRange*`, `customXml*RangeStart` or `customXml*RangeEnd`, even without a matching boundary | `tracked_changes` |
| Part path containing `revision` or `trackedchange`, or type containing `revision` | `tracked_changes` |
| Archive or member comments, part path containing `comment` or `/persons/`, type containing `comment`, `comment*` or `threadedComment` elements | `comments` |
| `Signature` or part path or type containing `signature` | `signed` |
| Part path containing `encrypt` | `encrypted` |
| `documentProtection`, `writeProtection`, `workbookProtection`, `modifyVerifier`, `encryptedData` | `protected` |
| `word/people.xml`, `ppt/authors.xml`, people relationships, `person`, `presenceInfo`, `authorLst`, `author` | `people` |
| `permStart@ed`, `pivotCacheDefinition@refreshedBy`, `fileSharing@userName`, `customWorkbookView@name` | `people` |
| `absPath`, file URIs, drive or network paths, local external or attached-template relationship targets | `local_path` |
| Nonstandard `docProps/` parts other than thumbnails, or property types pointing outside the standard property parts | `unknown_properties` |
| Metadata, comments or signatures in embedded JPEG or PNG images, including thumbnails | `embedded_metadata` |
| Unreadable images, unsupported thumbnail or media formats, or missing or nonstandard thumbnail targets | `unchecked` |
| `xl/connections.xml`, `ppt/tags/*`, `mailMerge`, `docVars` | `unchecked` |
| Embedded packages, including workbooks in charts, OLE objects, `embeddings/`, nested ZIP or compound files and package or OLE relationships | `unchecked` |
| Custom XML stores and relationships outside the empty Word bibliography exception below | `unchecked` |

Part and type matching ignores case. Types include relationship `Type` and
`ContentType`. The standard property parts are `docProps/core.xml`,
`docProps/app.xml` and `docProps/custom.xml`. Stripping replaces them with
empty roots and preserves other parts.

The empty Word bibliography exception requires a childless `Sources` root in
the bibliography namespace with no text, comments or processing instructions.
Only `SelectedStyle`, `StyleName` and `Version` attributes are allowed.
Matching item properties may contain only a datastore UUID and bibliography
schema references. Populated bibliographies block publication.

Plain table layout (`vMerge` and `gridSpan`) and Excel `sheetProtection` are
allowed and preserved. Excel `printerSettings*.bin` is copied without inspecting
its settings and may contain printer or server names. Review these separately
along with body text and form values.
