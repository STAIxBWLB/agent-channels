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
after caching dependencies. Tests use generated inputs and the small synthetic
producer files below. The installed-tool HWP and HWPX test runs when `ahwp` is
available. A Unix test simulates missing support and failed final verification.

`clean` means every component was recognized under the format policy, with
no metadata fields and no refusals. `container_data` counts data discarded
by the rewrite. It makes the input non-clean but permits a verified copy if
no refusals apply. An unrecognized component that would survive gives
`unchecked` and blocks publication. Specific labels such as `people`, `comments`, `signed`,
`tracked_changes`, `protected` and `local_path` help explain refusals.
Malformed, encrypted or oversized files can fail before a report is available.
Only a successful, clean report passes. Reports use fixed keys and counts,
including `other_property` for arbitrary property names.

`strip` inspects the original, writes a private candidate, reopens and inspects
it and compares the input bytes again before no-clobber publication. Existing
destinations (including hard links), symlinks and parent traversal are rejected.
Unix writers lock the workspace directory. Other processes must keep workspace
directories and links stable throughout the operation.

Review body content separately, including hidden text, formulas, field codes,
alternative text, sheet and style names and allowed link addresses. Embedded
color profiles are outside this policy. No URL is fetched.

### OOXML

Most files saved by desktop Office applications are still refused. Broader
desktop support is tracked in [#17](https://github.com/STAIxBWLB/agent-channels/issues/17).

- The [part table](../crates/achan-sanitize/src/package/parts.txt) defines the
  format, path pattern, relationship type, content type and XML root or image
  format. `@` means the format directory, `#` a number and `*` in an image
  filename a single nonempty basename. Every part must be reachable from
  `_rels/.rels`. Relationship files belong to reachable sources. Content
  types must agree with the part table. Orphans, bytes before or after the ZIP,
  explicit directory entries, saved folder paths and unlisted binary parts
  (including printer settings) prevent stripping. Local and central ZIP
  headers must agree on member names.
- Fresh ZIP headers discard extra fields and comments. Each local or central
  header containing extra data counts once in `container_data`, as does each
  archive or member comment. Document comments still block publication.
- Internal targets must resolve to package members. External relationships
  can only be hyperlinks with parsed HTTP, HTTPS or mailto URIs.
- The [namespace table](../crates/achan-sanitize/src/package/namespaces.txt)
  maps URIs to stable aliases. [Declaration-only URIs](../crates/achan-sanitize/src/package/declarations.txt)
  from the [Open XML SDK namespace registry](https://github.com/dotnet/Open-XML-SDK/blob/main/data/namespaces.json)
  permit unused Office declarations. Using their elements or attributes
  still blocks publication. XML comments, processing instructions and
  unknown namespaces are refused. Each section of the
  [vocabulary table](../crates/achan-sanitize/src/package/vocabulary.txt)
  lists accepted elements and their attributes under a specific part root.
  This includes settings, styles, themes, the workbook, presentation and
  properties. Add a synthetic test with each new table entry.
- Body roots marked with a leading `*` use namespace checks and the review,
  identity and protection checks in [the walker](../crates/achan-sanitize/src/package/office.rs).
  Element rules use both namespace URI and local name. A DrawingML
  `moveTo` draws a path and passes. A WordprocessingML `moveTo` is a
  tracked change and blocks publication. Headers, footers, notes, drawings
  and charts use the same checks. Plain
  table layout, worksheet `sheetProtection` and inactive workbook protection
  survive. Review comments,
  Word revision markup and author attributes, named permissions, personal
  workbook views, document or workbook protection and signatures block copies.
- Cleaning replaces the standard core, application and custom property parts
  with empty roots. [Identifier rules](../crates/achan-sanitize/src/package/identifiers.rs)
  count Word document, revision and numbering context IDs and Excel application,
  calculation and theme versions. Stripping removes the corresponding XML
  ranges from settings, styles, numbering and the workbook. The remaining
  XML bytes, including layout, compatibility settings, sheet and style
  references and the datastore binding of an empty bibliography, stay intact.
  Revision attributes in body parts (such as `w:rsidR`) can remain.
  JPEG and PNG images, including thumbnails, must already pass inspection.
  Metadata in them gives `embedded_metadata`.
- Word may include a childless bibliography `Sources` with only `SelectedStyle`,
  `StyleName` and `Version` attributes. Item properties may contain just the
  datastore UUID and bibliography schema references. Populated stores, other
  custom XML, macros, embedded workbooks (including those behind charts), OLE,
  unlisted styles or extensions, non-JPEG/PNG media and even empty comments
  parts are outside the current tables.

### PDF

- Each prefix before `%PDF-`, suffix after the final `%%EOF` record and
  unlisted active trailer key counts once in `container_data`. A single
  optional LF, CR or CRLF belongs to the end record. Encryption is refused.
  The writer creates a fresh trailer and omits the surrounding bytes.
- A file is refused if a removed object remains reachable through another
  reference. The inspector and writer check the entire graph of references
  from Info, trailer values and XMP streams at every supported level,
  including metadata objects without an explicit type.
- The [role table](../crates/achan-sanitize/src/pdf/roles.rs) controls the
  active trailer (including cross-reference stream trailers), catalog,
  page tree, pages, outlines, destination name trees, links, actions,
  resources and streams. Indirect objects are checked in each role in which
  they occur. Only link annotations are supported. Only internal `GoTo` and
  HTTP, HTTPS or mailto `URI` actions pass, including additional actions,
  catalog open actions, outline actions and chained actions.
- Forms (`AcroForm`), optional layers (`OCProperties`), attachments,
  `PieceInfo`, signatures and unknown keys in retained dictionaries block copies. The tables support
  Type 1, TrueType, Type 0 and CID fonts, descriptors, Unicode maps, images,
  Form XObjects, color spaces, graphics states, patterns, shadings, groups,
  viewer preferences and basic tagged structure trees. Font program bytes
  are preserved without inspecting their internal metadata. Type 3 fonts,
  unlisted structure attributes and unsupported graphics or filter types
  block publication. A single DCT filter on an image triggers JPEG inspection. JPEG 2000 and
  multi-filter JPEG streams are refused.
- Stripping rebuilds the PDF without previous revisions, Info, trailer ID,
  metadata references or unreachable objects. The body stream bytes remain.

### Other formats

- JPEG and PNG keep the recognized decoding and color data. Other markers
  and chunks count as metadata. Stripping copies the remaining bytes without
  recompressing pixels. Removing EXIF orientation can affect display. Comments
  and signatures block publication.
- HWP and HWPX delegate to `ahwp redact --metadata-only --verify` and a
  separate verification dry run. Titles, previews and other values outside
  the document tool's policy can remain.
- ZIP containers support inspection only. The inspector aggregates supported
  members without extracting them. Inputs and total expansion each have a
  64 MiB limit, with at most 2048 entries per archive and three nested levels.

### Producer fixtures

The [synthetic fixtures](fixtures/sanitize) include default templates alongside
supported variants. `ac4_producer_round_trips` checks source hashes, marker-free
reports and reinspection for nine files. It compares OOXML body members,
including headers, footers, sheets, charts and notes, or each PDF page's
content, font programs and Unicode maps. Tests separately check changed
document-level identifiers and unchanged neighboring settings.
`ac4_producer_package_with_extras` adds extra fields to both headers of a
POI document and compares the body after stripping. The python-pptx sample
includes a freeform shape. The container tests check input and removal
counts, marker absence in the copy and a clean second inspection.

| Format | Producers | Exercised features |
| --- | --- | --- |
| DOCX | python-docx 1.2.0 and Apache POI 5.4.1 | Heading, table, header, footer and list formatting |
| XLSX | openpyxl 3.1.5 and XlsxWriter 3.2.9 | Bold, fills, borders, number format, alignment, differential formatting and a chart |
| PPTX | python-pptx 1.0.2 and Apache POI 5.4.1 | Slide text, tables and speaker notes |
| PDF | ReportLab 4.4.10, Quartz and pypdf 6.10.2 | Korean text with embedded TrueType subsets, graphics state, color profiles and a rectangle |

`default_template_previews_and_printer_settings_block_publication` checks
the three ordinary templates that still fail. The python-docx and POI slide
previews contain padding after the JPEG. The python-pptx template includes
EXIF and printer settings. The generators also save variants without these
components to isolate the body and layout checks. The default openpyxl
workbook includes an empty protection element and passes.

For regeneration only, run [make.py](fixtures/sanitize/make.py) and
[make.swift](fixtures/sanitize/make.swift) with the path to
`GowunBatang-Regular.ttf` as their first argument. The two PDF writers embed
subsets of [Gowun Batang under SIL OFL 1.1](https://github.com/google/fonts/blob/main/ofl/gowunbatang/OFL.txt).
Run [Make.java](fixtures/sanitize/Make.java) with POI and its dependencies
on the classpath. Use an empty directory. Offline tests read the generated
files directly.
