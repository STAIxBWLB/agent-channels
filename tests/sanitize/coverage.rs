use super::*;

pub(super) fn blocked(cases: Vec<(&str, Vec<u8>)>) {
    let dir = tempfile::tempdir().unwrap();
    let mut missed = vec![];
    for (name, bytes) in cases {
        let root = dir.path();
        fs::write(root.join(name), &bytes).unwrap();
        let report = run(root, &["inspect", name], true);
        if report["clean"] != false
            || !report["refusals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "unchecked")
        {
            missed.push(name);
            continue;
        }
        let dest = format!("copy-{name}");
        run(root, &["strip", name, "-o", &dest], false);
        assert!(!root.join(dest).exists());
        assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
    }
    assert!(missed.is_empty(), "unchecked missing for {missed:?}");
}

fn link(kind: &str, target: &str, mode: &str) -> Vec<u8> {
    let xml = format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}" TargetMode="{mode}" Target="{target}"/></Relationships>"#
    );
    office_parts(
        "docx",
        "",
        "",
        &[("word/_rels/document.xml.rels", xml.as_bytes())],
    )
}

#[test]
fn ac3_package() {
    let part = |name: &str, data: &[u8]| office_parts("docx", "", "", &[(name, data)]);
    let plain = office_parts("docx", "", "", &[]);
    let mut zip = archive(&[]);
    zip[20..].copy_from_slice(&(MARK.len() as u16).to_le_bytes());
    zip.extend(MARK.as_bytes());
    blocked(vec![
        ("unknown.docx", part("word/extra.xml", b"<invented/>")),
        ("orphan.docx", part("word/media/image1.jpg", &jpeg(false))),
        ("binary.docx", part("word/data.bin", &zip)),
        (
            "prefix.docx",
            part(
                "word/data.bin",
                &[b"prefix".as_slice(), &archive(&[("item", MARK.as_bytes())])].concat(),
            ),
        ),
        (
            "printer.xlsx",
            office_parts(
                "xlsx",
                "",
                "",
                &[("xl/printerSettings/printerSettings1.bin", MARK.as_bytes())],
            ),
        ),
        ("before.docx", [MARK.as_bytes(), &plain].concat()),
        ("after.docx", [plain.as_slice(), MARK.as_bytes()].concat()),
        ("type.docx", link("invented", "document.xml", "Internal")),
        (
            "wrong-role.docx",
            link("settings", "document.xml", "Internal"),
        ),
        ("missing.docx", link("settings", "settings.xml", "Internal")),
        ("scheme.docx", link("hyperlink", "invented:abc", "External")),
        (
            "colon.docx",
            link("hyperlink", "/tmp/a:b/x.dotx", "External"),
        ),
        (
            "template.docx",
            link("attachedTemplate", "https://example.invalid/", "External"),
        ),
    ]);
}

#[test]
fn ac3_vocabulary() {
    let body = |extra| office_parts("docx", extra, "", &[]);
    blocked(vec![
        ("element.docx", body(r#"<i:p xmlns:i="urn:invented"/>"#)),
        (
            "attribute.docx",
            body(r#"<w:p xmlns:i="urn:invented" i:id="1"/>"#),
        ),
        ("comment.docx", body("<!--PRIVATE_MARKER-->")),
        ("pi.docx", body("<?invented PRIVATE_MARKER?>")),
        ("tag.xlsx", office_parts("xlsx", "<w:invented/>", "", &[])),
        (
            "attr.xlsx",
            office_parts("xlsx", r#"<w:bookViews invented="1"/>"#, "", &[]),
        ),
        ("tag.pptx", office_parts("pptx", "<w:invented/>", "", &[])),
        (
            "attr.pptx",
            office_parts("pptx", r#"<w:sldIdLst invented="1"/>"#, "", &[]),
        ),
    ]);
}

#[test]
fn ac3_raster() {
    let mut jpg = jpeg(false);
    let mut segment = vec![255, 240, 0, (MARK.len() + 2) as u8];
    segment.extend(MARK.as_bytes());
    jpg.splice(2..2, segment);
    let mut png = raster(ImageFormat::Png);
    let end = 41 + u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
    png[37..41].copy_from_slice(b"vpAg");
    let crc = crc32fast::hash(&png[37..end]);
    png[end..end + 4].copy_from_slice(&crc.to_be_bytes());
    let tmp = tempfile::tempdir().unwrap();
    for (name, data, field) in [
        ("extra.png", png, "other_chunk"),
        ("extra.jpg", jpg, "other_marker"),
    ] {
        fs::write(tmp.path().join(name), data).unwrap();
        let result = run(tmp.path(), &["inspect", name], true);
        assert_eq!(result["fields"][field], 1, "{name}");
        round_trip(tmp.path(), name, field);
    }
}

fn body(data: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    use std::io::Read;
    let mut parts = std::collections::BTreeMap::new();
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).unwrap();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let mut bytes = vec![];
        file.read_to_end(&mut bytes).unwrap();
        if !matches!(
            file.name(),
            "docProps/app.xml" | "docProps/core.xml" | "docProps/custom.xml"
        ) {
            parts.insert(file.name().to_owned(), bytes);
        }
    }
    assert!(!parts.is_empty());
    parts
}

#[test]
fn ac4_producer_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in [
        "python-docx.docx",
        "poi.docx",
        "openpyxl.xlsx",
        "xlsxwriter.xlsx",
        "python-pptx.pptx",
        "poi.pptx",
    ] {
        let source = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/sanitize")
                .join(name),
        )
        .unwrap();
        fs::write(root.join(name), &source).unwrap();
        let before = run(root, &["inspect", name], true);
        assert_eq!(before["refusals"], serde_json::json!([]), "{name}");
        assert_eq!(before["fields"]["author"], 1, "{name}");
        let cleaned = round_trip(root, name, "author");
        let original = body(&source);
        let copy = body(&cleaned);
        assert!(original.keys().eq(copy.keys()), "{name}");
        for (member, data) in original {
            let after = &copy[&member];
            if name == "python-pptx.pptx" && member.ends_with(".xml") {
                // The default slide layouts and notes carry a creation ID.
                // Only its enclosing extension may disappear.
                let mut expected = String::from_utf8(data).unwrap();
                while let Some(id) = expected.find("<p14:creationId ") {
                    let start = expected[..id].rfind("<p:ext ").unwrap();
                    let end = id + expected[id..].find("</p:ext>").unwrap() + "</p:ext>".len();
                    expected.replace_range(start..end, "");
                }
                assert!(expected.as_bytes() == after, "{name} {member}");
                continue;
            }
            let stripped: &[&str] = match member.as_str() {
                "word/settings.xml" if name == "python-docx.docx" => &["<w:rsid", "<w14:docId"],
                "word/styles.xml" | "word/stylesWithEffects.xml" => &["<w:rsid"],
                "word/numbering.xml" => &["<w:nsid", "<w:tmpl"],
                "xl/workbook.xml" if name == "xlsxwriter.xlsx" => {
                    &["<fileVersion", "calcId=", "defaultThemeVersion="]
                }
                "xl/workbook.xml" => &["calcId="],
                _ => &[],
            };
            if stripped.is_empty() {
                assert!(&data == after, "{name} {member}");
            } else {
                assert!(!after.is_empty());
                for field in stripped {
                    assert!(
                        std::str::from_utf8(&data).unwrap().contains(field),
                        "{name} {field}"
                    );
                    assert!(
                        !std::str::from_utf8(after).unwrap().contains(field),
                        "{name} {field}"
                    );
                }
            }
        }
    }
}

#[test]
fn recognized_external_hyperlinks_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, data) in [
        (
            "http.docx",
            link("hyperlink", "HTTP://example.invalid/", "External"),
        ),
        (
            "https.docx",
            link("hyperlink", "HTTPS://example.invalid/", "External"),
        ),
        (
            "email.docx",
            link("hyperlink", "mailto:test@example.invalid", "External"),
        ),
    ] {
        fs::write(root.join(name), &data).unwrap();
        let dest = format!("copy-{name}");
        assert_eq!(run(root, &["inspect", name], true)["clean"], true, "{name}");
        assert_eq!(
            run(root, &["strip", name, "-o", &dest], true)["clean"],
            true
        );
        let copy = fs::read(root.join(dest)).unwrap();
        assert!(body(&data) == body(&copy));
    }
}

#[test]
fn ac3_declared_parts() {
    let word = |extra: &str| {
        office_parts("docx","","",&[("word/settings.xml",format!(r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{extra}</w:settings>"#).as_bytes())])
    };
    let settings = word("<w:zoom w:val=\"bestFit\"/>");
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("settings.docx"), &settings).unwrap();
    assert_eq!(
        run(tmp.path(), &["inspect", "settings.docx"], true)["clean"],
        true
    );
    let mut zip = zip::ZipArchive::new(Cursor::new(settings)).unwrap();
    let files: Vec<_> = (0..zip.len())
        .map(|i| {
            let file = zip.by_index(i).unwrap();
            (
                file.name().to_owned(),
                std::io::read_to_string(file).unwrap(),
            )
        })
        .collect();
    let change = |part: &str, from: &str, to: &str| {
        let replaced: Vec<_> = files
            .iter()
            .map(|(name, text)| {
                (
                    name.as_str(),
                    if name == part {
                        text.replace(from, to)
                    } else {
                        text.clone()
                    },
                )
            })
            .collect();
        archive(
            &replaced
                .iter()
                .map(|(n, b)| (*n, b.as_bytes()))
                .collect::<Vec<_>>(),
        )
    };
    blocked(vec![
        ("settings-tag.docx", word("<w:invented/>")),
        ("settings-attr.docx", word("<w:zoom w:invented=\"1\"/>")),
        (
            "types.docx",
            change(
                "[Content_Types].xml",
                "wordprocessingml.settings",
                "wordprocessingml.invented",
            ),
        ),
        (
            "relation.docx",
            change(
                "word/_rels/document.xml.rels",
                "/relationships/settings",
                "/relationships/invented",
            ),
        ),
        (
            "types-pi.docx",
            change(
                "[Content_Types].xml",
                "</Types>",
                "<?invented PRIVATE_MARKER?></Types>",
            ),
        ),
        (
            "props.docx",
            change(
                "docProps/core.xml",
                "</cp:coreProperties>",
                "<cp:invented/></cp:coreProperties>",
            ),
        ),
        (
            "unused-namespace.docx",
            word(r#"<w:zoom xmlns:x="urn:invented"/>"#),
        ),
    ]);
}

#[test]
fn word_document_id_is_removed_without_reserializing_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let settings = |id: &str| {
        format!(
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:other="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:zoom w:val='bestFit'/>{id}
  <other:defaultImageDpi other:val="300"/>
</w:settings>"#
        )
    };
    let source = |id: &str| {
        office_parts(
            "docx",
            "",
            "",
            &[("word/settings.xml", settings(id).as_bytes())],
        )
    };
    for (name, id) in [
        ("short.docx", r#"<other:docId other:val="24062061"/>"#),
        (
            "paired.docx",
            r#"<other:docId other:val="PRIVATE_MARKER"></other:docId>"#,
        ),
    ] {
        let bytes = source(id);
        fs::write(root.join(name), &bytes).unwrap();
        let report = run(root, &["inspect", name], true);
        assert_eq!(report["clean"], false);
        assert_eq!(report["fields"], serde_json::json!({"document_id":1}));
        let copy = round_trip(root, name, "document_id");
        assert!(body(&copy) == body(&source("")), "{name}");
    }
    blocked(vec![
        (
            "nested.docx",
            source("<other:docId><w:zoom/></other:docId>"),
        ),
        (
            "misplaced.docx",
            office_parts(
                "docx",
                r#"<w:body xmlns:x="http://schemas.microsoft.com/office/word/2010/wordml"><x:docId x:val="PRIVATE_MARKER"/></w:body>"#,
                "",
                &[],
            ),
        ),
    ]);
}

#[test]
fn default_template_previews_and_printer_settings_are_removed() {
    let fixture = |name| {
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/sanitize")
                .join(name),
        )
        .unwrap()
    };
    for name in ["default.docx", "default.pptx", "default-poi.pptx"] {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(name), fixture(name)).unwrap();
        let report = run(
            tmp.path(),
            &["strip", name, "-o", &format!("clean-{name}")],
            true,
        );
        assert_eq!(report["clean"], true);
        assert!(report["removed"]["thumbnail"] == 1 || report["removed"]["printer_settings"] == 1);
    }
}

#[test]
fn declared_office_extensions_do_not_authorize_new_vocabulary() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, bytes) in [
        (
            "word.docx",
            office_parts(
                "docx",
                r#"<w:body xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"/>"#,
                "",
                &[],
            ),
        ),
        (
            "excel.xlsx",
            office_parts(
                "xlsx",
                r#"<w:bookViews xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac"/><w:workbookProtection lockStructure="false"/>"#,
                "",
                &[],
            ),
        ),
    ] {
        fs::write(root.join(name), bytes).unwrap();
        assert_eq!(run(root, &["inspect", name], true)["clean"], true);
    }
    blocked(vec![
        (
            "word.docx",
            office_parts(
                "docx",
                r#"<w15:invented xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"/>"#,
                "",
                &[],
            ),
        ),
        (
            "excel.xlsx",
            office_parts(
                "xlsx",
                r#"<w:bookViews xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" x14ac:invented="1"/>"#,
                "",
                &[],
            ),
        ),
    ]);
    assert_refused(vec![
        (
            "locked.xlsx",
            office_parts(
                "xlsx",
                r#"<w:workbookProtection lockStructure="1"/>"#,
                "",
                &[],
            ),
            "protected",
        ),
        (
            "password.xlsx",
            office_parts(
                "xlsx",
                r#"<w:workbookProtection workbookPassword="PRIVATE_MARKER"/>"#,
                "",
                &[],
            ),
            "protected",
        ),
    ]);
}

#[test]
fn document_level_identifiers_are_counted_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let settings=br#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:rsids><w:rsidRoot w:val="PRIVATE_MARKER"/><w:rsid w:val="12345678"/></w:rsids><w:zoom w:val="bestFit"/></w:settings>"#;
    let doc = office_parts(
        "docx",
        r#"<w:body><w:p w:rsidR="12345678"/></w:body>"#,
        "",
        &[("word/settings.xml", settings)],
    );
    let book = office_parts(
        "xlsx",
        r#"<w:fileVersion appName="PRIVATE_MARKER" rupBuild="2020"/><w:workbookPr defaultThemeVersion="12"/><w:calcPr calcId="1234" fullCalcOnLoad="1"/>"#,
        "",
        &[],
    );
    for (name, data, part, fields, preserved) in [
        (
            "ids.docx",
            doc,
            "word/settings.xml",
            serde_json::json!({"revision_id":2}),
            "bestFit",
        ),
        (
            "app.xlsx",
            book,
            "xl/workbook.xml",
            serde_json::json!({"application_version":1,"calculation_id":1,"theme_version":1}),
            "fullCalcOnLoad",
        ),
    ] {
        fs::write(root.join(name), &data).unwrap();
        let report = run(root, &["inspect", name], true);
        assert_eq!(report["fields"], fields);
        let dest = format!("clean-{name}");
        let result = run(root, &["strip", name, "-o", &dest], true);
        assert_eq!(result["removed"], fields);
        assert_eq!(run(root, &["inspect", &dest], true)["clean"], true);
        let cleaned = body(&fs::read(root.join(dest)).unwrap());
        let xml = std::str::from_utf8(&cleaned[part]).unwrap();
        assert!(xml.contains(preserved) && !xml.contains(MARK));
        if name.ends_with("docx") {
            assert_eq!(
                cleaned["word/document.xml"],
                body(&data)["word/document.xml"]
            );
        }
        assert!(fs::read(root.join(name)).unwrap() == data);
    }
}

#[test]
fn ac3_spreadsheet_revisions_block_publication() {
    let workbook = |markup: &str| {
        let xml = format!(
            r#"<s:worksheet xmlns:s="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><s:sheetData/>{markup}</s:worksheet>"#
        );
        office_parts(
            "xlsx",
            "",
            "",
            &[("xl/worksheets/sheet1.xml", xml.as_bytes())],
        )
    };
    let dir = tempfile::tempdir().unwrap();
    let control = workbook(r#"<s:mergeCells><s:mergeCell ref="A1:B1"/></s:mergeCells>"#);
    fs::write(dir.path().join("control.xlsx"), &control).unwrap();
    assert_eq!(
        run(dir.path(), &["inspect", "control.xlsx"], true)["clean"],
        true
    );
    run(
        dir.path(),
        &["strip", "control.xlsx", "-o", "copy.xlsx"],
        true,
    );
    assert!(body(&control) == body(&fs::read(dir.path().join("copy.xlsx")).unwrap()));
    for tag in ["cellIns", "cellDel", "cellMerge", "revision"] {
        let name = format!("{tag}.xlsx");
        let book = workbook(&format!(r#"<s:{tag} id="PRIVATE_MARKER"/>"#));
        assert_refused(vec![(&name, book, "tracked_changes")]);
    }
}

fn container_copies(cases: Vec<(&str, Vec<u8>, u64)>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, data, count) in cases {
        let has_marker = |b: &[u8]| b.windows(MARK.len()).any(|w| w == MARK.as_bytes());
        assert!(has_marker(&data), "{name}");
        fs::write(root.join(name), &data).unwrap();
        let report = run(root, &["inspect", name], true);
        assert_eq!(report["clean"], false, "{name}");
        assert_eq!(report["refusals"], serde_json::json!([]), "{name}");
        assert_eq!(report["fields"]["container_data"], count, "{name}");
        let dest = format!("clean-{name}");
        let result = run(root, &["strip", name, "-o", &dest], true);
        assert_eq!(result["removed"]["container_data"], count, "{name}");
        assert_eq!(result["clean"], true);
        assert_eq!(run(root, &["inspect", &dest], true)["clean"], true);
        let copy = fs::read(root.join(dest)).unwrap();
        assert!(!has_marker(&copy), "{name}");
        assert!(fs::read(root.join(name)).unwrap() == data);
        assert!(body(&data) == body(&copy));
    }
}

// Move the directory and all affected local offsets so the reader can still
// open every member. The inserted bytes aren't part of any member.
fn zip_gap(mut bytes: Vec<u8>, between: bool) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let cd = zip.central_directory_start() as usize;
    let at = if between {
        zip.by_index(1).unwrap().header_start() as usize
    } else {
        cd
    };
    let mut offsets = vec![];
    for i in 0..zip.len() {
        let file = zip.by_index(i).unwrap();
        if file.header_start() >= at as u64 {
            offsets.push((
                file.central_header_start() as usize + 42,
                file.header_start() as usize,
            ));
        }
    }
    drop(zip);
    offsets.push((bytes.len() - 22 + 16, cd));
    for (field, offset) in offsets {
        bytes[field..field + 4].copy_from_slice(&((offset + MARK.len()) as u32).to_le_bytes());
    }
    bytes.splice(at..at, MARK.bytes());
    bytes
}

#[test]
fn ac3_zip_gap_between_members() {
    let plain = office_parts("docx", "", "", &[]);
    let poi = include_bytes!("../fixtures/sanitize/poi.docx");
    container_copies(vec![
        ("between.docx", zip_gap(plain, true), 1),
        ("after-descriptor.docx", zip_gap(poi.to_vec(), true), 1),
    ]);
}

#[test]
fn ac3_zip_gap_before_directory() {
    let plain = office_parts("xlsx", "", "", &[]);
    container_copies(vec![
        ("tail.xlsx", zip_gap(plain.clone(), false), 1),
        ("both.xlsx", zip_gap(zip_gap(plain, true), false), 2),
    ]);
}

#[test]
fn ac3_zip_gap_after_deflate_stream() {
    let mut bytes = zip_gap(office_parts("docx", "", "", &[]), true);
    let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let cd = zip.central_directory_start() as usize;
    let first = zip.by_index(0).unwrap();
    assert_eq!(first.compression(), zip::CompressionMethod::Deflated);
    let size = first.compressed_size() as usize + MARK.len();
    drop(first);
    drop(zip);
    // A reader may finish the stream before its declared compressed size.
    for at in [18, cd + 20] {
        bytes[at..at + 4].copy_from_slice(&(size as u32).to_le_bytes());
    }
    container_copies(vec![("padded.docx", bytes, 1)]);
}

#[test]
fn zip_stored_member_is_inspected() {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("doc.docx", options).unwrap();
    zip.write_all(&office("docx", "")).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("stored.zip"),
        zip.finish().unwrap().into_inner(),
    )
    .unwrap();
    let report = run(tmp.path(), &["inspect", "stored.zip"], true);
    assert_eq!(report["fields"], serde_json::json!({"author": 1}));
    assert_eq!(report["refusals"], serde_json::json!(["zip_container"]));
}

#[test]
fn zip_member_size_and_crc_must_match() {
    let plain = office_parts("docx", "", "", &[]);
    let cd = zip::ZipArchive::new(Cursor::new(&plain))
        .unwrap()
        .central_directory_start() as usize;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, local, central) in [("crc.docx", 14, 16), ("size.docx", 22, 24)] {
        let mut bytes = plain.clone();
        bytes[local] ^= 1;
        bytes[cd + central] ^= 1;
        fs::write(root.join(name), &bytes).unwrap();
        run(root, &["inspect", name], false);
        run(root, &["strip", name, "-o", "copy.docx"], false);
        assert!(!root.join("copy.docx").exists());
        assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
    }
}

#[test]
fn ac3_zip_descriptor_boundaries() {
    let poi = include_bytes!("../fixtures/sanitize/poi.docx");
    let cd = zip::ZipArchive::new(Cursor::new(poi))
        .unwrap()
        .central_directory_start() as usize;
    assert_eq!(poi[cd - 16..cd - 12], [80, 75, 7, 8]);
    let mut bad = poi.to_vec();
    bad[cd - 12] ^= 1;
    let mut flags = poi.to_vec();
    flags[6] ^= 8;
    blocked(vec![("bad-crc.docx", bad), ("flags.docx", flags)]);

    // The four-byte descriptor signature is optional.
    let mut unsigned = poi.to_vec();
    unsigned.drain(cd - 16..cd - 12);
    let offset = unsigned.len() - 22 + 16;
    unsigned[offset..offset + 4].copy_from_slice(&((cd - 4) as u32).to_le_bytes());
    container_copies(vec![("unsigned.docx", zip_gap(unsigned, false), 1)]);
}

#[test]
fn ac3_zip_physical_record_order_and_overlap() {
    let mut bytes = office_parts("docx", "", "", &[]);
    let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let cd = zip.central_directory_start() as usize;
    let second = zip.by_index(1).unwrap().central_header_start() as usize;
    let size = zip.by_index(0).unwrap().compressed_size() as u32;
    drop(zip);
    let end = bytes.len() - 22;
    let mut overlap = bytes.clone();
    for at in [18, cd + 20] {
        overlap[at..at + 4].copy_from_slice(&(size + 1).to_le_bytes());
    }
    // Rotate only the directory. Physical file order and payloads stay intact.
    bytes[cd..end].rotate_left(second - cd);
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("ordered.docx"), &bytes).unwrap();
    assert_eq!(
        run(tmp.path(), &["inspect", "ordered.docx"], true)["clean"],
        true
    );
    blocked(vec![("overlap.docx", overlap)]);
}

#[test]
fn ac3_zip_gap_after_directory_entries() {
    let mut bytes = office_parts("pptx", "", "", &[]);
    let end = bytes.len() - 22;
    let cd = zip::ZipArchive::new(Cursor::new(&bytes))
        .unwrap()
        .central_directory_start() as usize;
    bytes[end + 12..end + 16].copy_from_slice(&((end - cd + MARK.len()) as u32).to_le_bytes());
    bytes.splice(end..end, MARK.bytes());
    container_copies(vec![("directory.pptx", bytes, 1)]);
}

// Put the extra field on the last member. Local and central headers have
// independent lengths, so test each in isolation as well as both together.
fn with_zip_extras(mut bytes: Vec<u8>, local: bool, central: bool) -> Vec<u8> {
    let mut extra = 0xcafeu16.to_le_bytes().to_vec();
    extra.extend((MARK.len() as u16).to_le_bytes());
    extra.extend(MARK.as_bytes());
    let end = bytes.len() - 22;
    let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let cd = zip.central_directory_start() as usize;
    let last = zip.by_index(zip.len() - 1).unwrap();
    let head = last.header_start() as usize;
    let directory = last.central_header_start() as usize;
    let payload = last.data_start() as usize;
    drop(last);
    drop(zip);
    if central {
        bytes[directory + 30..directory + 32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        bytes[end + 12..end + 16].copy_from_slice(&((end - cd + extra.len()) as u32).to_le_bytes());
        bytes.splice(end..end, extra.iter().copied());
    }
    if local {
        bytes[head + 28..head + 30].copy_from_slice(&(extra.len() as u16).to_le_bytes());
        let offset = bytes.len() - 22 + 16;
        bytes[offset..offset + 4].copy_from_slice(&((cd + extra.len()) as u32).to_le_bytes());
        bytes.splice(payload..payload, extra);
    }
    bytes
}

#[test]
fn ac3_zip_header_extra_fields() {
    let plain = office_parts("docx", "", "", &[]);
    let mut mismatch = plain.clone();
    mismatch[30] = b'X';
    blocked(vec![("mismatch.docx", mismatch)]);
    container_copies(vec![
        ("local.docx", with_zip_extras(plain.clone(), true, false), 1),
        (
            "central.docx",
            with_zip_extras(plain.clone(), false, true),
            1,
        ),
        ("both.docx", with_zip_extras(plain, true, true), 2),
    ]);
}

#[test]
fn ac3_zip_comments() {
    let plain = office_parts("docx", "", "", &[]);
    let mut archive = plain.clone();
    let end = archive.len();
    archive[end - 2..].copy_from_slice(&(MARK.len() as u16).to_le_bytes());
    archive.extend(MARK.as_bytes());
    let mut member = plain;
    let end = member.len() - 22;
    let mut zip = zip::ZipArchive::new(Cursor::new(&member)).unwrap();
    let cd = zip.central_directory_start() as usize;
    let last = zip.by_index(zip.len() - 1).unwrap().central_header_start() as usize;
    member[last + 32..last + 34].copy_from_slice(&(MARK.len() as u16).to_le_bytes());
    member[end + 12..end + 16].copy_from_slice(&((end - cd + MARK.len()) as u32).to_le_bytes());
    member.splice(end..end, MARK.bytes());
    container_copies(vec![
        ("archive.docx", archive, 1),
        ("member.docx", member, 1),
    ]);
}

#[test]
fn ac4_producer_package_with_extras() {
    let mut source = include_bytes!("../fixtures/sanitize/poi.docx").to_vec();
    source = with_zip_extras(source, true, true);
    container_copies(vec![("poi.docx", source, 2)]);
}

#[test]
fn drawing_paths_are_not_word_revisions() {
    let deck = include_bytes!("../fixtures/sanitize/python-pptx.pptx");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("shape.pptx"), deck).unwrap();
    let original = body(deck);
    let slide = "ppt/slides/slide1.xml";
    assert!(
        std::str::from_utf8(&original[slide])
            .unwrap()
            .contains("<a:moveTo>")
    );
    assert_eq!(
        run(root, &["inspect", "shape.pptx"], true)["refusals"],
        serde_json::json!([])
    );
    let copy = round_trip(root, "shape.pptx", "author");
    assert_eq!(body(&copy)[slide], original[slide]);
    assert_refused(vec![(
        "move.docx",
        office("docx", "<w:moveTo/>"),
        "tracked_changes",
    )]);
}
