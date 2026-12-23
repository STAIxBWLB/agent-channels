# Office package vocabulary

The source is [Open XML SDK v3.5.1](https://github.com/dotnet/Open-XML-SDK/tree/3139fdfd27414548a41555f7848d5728f6e71a42/data) at commit 3139fdfd27414548a41555f7848d5728f6e71a42.
The pinned repository license permits copying and modifying these data with the notice below.
The upstream NOTICE identifies StyleCopAnalyzers, which is not part of these tables.
No schema archive or upstream JSON is distributed.

## License

```text
The MIT License (MIT)

Copyright (c) .NET Foundation and Contributors

All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Derivation and review

The tables describe a subset of transitional Office documents. For each
selected part family, use the part content type and relationship in
`data/parts`, and resolve prefixes through `data/namespaces.json`.
In `data/schemas`, take the element after the slash in each type name,
then collect attribute QNames from the type and its abstract base.
Drop the leading colon on unqualified attributes. Group by part root,
expand the compatibility toggles from the children of `w:CT_Compat`, and
sort and deduplicate the selected layout, typography, geometry and chart
entries. Retain the previously reviewed package and property rules.
The `[*]` section is shared by the body roots marked in `parts.txt`.
The walker compares namespace URIs, so renaming XML prefixes has no effect.
An unused namespace declaration grants no permission to use a name.
This is an allowlist, not a complete Office schema validator.

The desktop additions use the SDK families for Office Math, Word shapes
and groups (wps, wpg), drawing positioning (wp14), VML geometry and Word
wrapping (w10). Select control properties from CT_SdtPr, glossary properties
from CT_DocPartPr, and web options from CT_WebSettings excluding framesets.
Include font descriptors, DrawingML effects and theme family extensions.
The Office 2004 core and September 2015 chart extension URIs observed in
desktop output are declaration-only. Neither enables elements or attributes.

## Sensitive fields

These are the manual decisions applied to the selected vocabulary. All
elements and attributes outside the table are refused, including unknown
extension payloads and unclassified schema entries.

| Data | Decision |
| --- | --- |
| Core creator, last modifier, dates, descriptions, titles, keywords, application, manager, company, template, hyperlink base and custom property names and values | Replace each property part with an empty root. |
| Preview image and printer binary | Drop each registered part, relationship and override. Remove Word printerSettings and Excel pageSetup references only when the relationship identifies a printer. Reject conflicting or reused references. |
| Excel pageSetup | Delete only the printer relationship attribute when other attributes exist. Preserve orientation, paper size, scaling and all other layout bytes. |
| thm15:themeFamily id and vid | Remove the single-purpose theme extension including its name. Preserve font panose, pitch and charset descriptors for rendering. |
| w:guid | Remove the glossary entry GUID under w:docPartPr. Retain w:placeholder/w:docPart by local name so that placeholder text resolves. |
| Unbound Word controls | Preserve w:id as a local control reference. Preserve w:alias, w:tag, descriptions and list labels as user content requiring manual review. |
| w:dataBinding and w15:dataBinding | Refuse XPath, prefix mappings and storeItemID together with the control. Clearing a source property can change displayed text, and cached values can survive detaching the binding. |
| VML and Word drawing IDs, anchor IDs and shape types | Keep local shape, group, positioning and connector references. Require a local fragment for v:shape type. Refuse direct image sources, linked shapes, URL styles, OLE and opaque o:gfxdata payloads. Drop EMF previews without rendering them. |
| w:activeWritingStyle, keyboard customizations and nonempty custom stores | Refuse tool and vendor fingerprints, executable shortcut bindings and stored external or personal data. |
| Word settings w14:docId and w15:docId, rsids, rsidRoot, rsid, numbering nsid and tmpl | Remove the identifier or revision list. Refuse an unexpected parent for a document ID. |
| Excel fileVersion, calcPr/@calcId and workbookPr/@defaultThemeVersion | Remove the version element and the two attributes. |
| Excel xr:revisionPtr including documentId, revIDLastSave, xr6 coauthor versions and xr10:uidLastSave | Remove the entire pointer. |
| Excel xr:uid on sheet and worksheet, xr2:uid on workbookView | Remove the attribute. Retain local sheetId and workbookViewId references. |
| Excel x15ac:absPath/@url | Remove the single-purpose workbook alternate-content block. Refuse standalone paths and wrappers with other content. |
| Chart c16:uniqueId and uniqueID, p14:creationId and modId, DrawingML a16:creationId | Remove the containing extension. Refuse mixed payloads. The chartTrackingRefBased and chartTrackingRefBase settings control chart behavior. They are not document IDs. |
| Relationship Id, Type, Target, TargetMode and XML r:id or r:embed | Resolve references within their source part. Require known internal parts or permitted external hyperlinks. Reject external images, templates, connections, externalData and external references. |
| Word mailMerge, dataSource, attachedTemplate, docVars, saveThroughXslt, named permissions, author, revisions, comments, people, Excel fileSharing userName, custom views, cached sources, PowerPoint authors | Refuse. Also refuse signatures, active document or workbook protection, macros and embedded objects. |
| Empty bibliography itemID, schemaRef URI, SelectedStyle and StyleName | Preserve only the supported empty bibliography and its schema binding. Refuse populated stores. |
| Theme, font, table, sheet, slide, style and glossary names, aliases, compatibility setting names and URIs, extension URIs, local numbering, style, row, slide, shape, field, bookmark, paragraph, revision and axis references | Preserve layout and local references. Keep body text, drawing titles and descriptions, formulas, field instructions, hyperlinks and tooltips for separate human review. No external data is fetched. |

The release notice is stored in `scripts/licenses/open-xml-sdk-3.5.1`
and collected by `scripts/notices.py`.
