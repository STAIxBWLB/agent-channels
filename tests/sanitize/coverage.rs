use super::*;

fn blocked(cases: Vec<(&str, Vec<u8>)>) {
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

fn annotation(action: lopdf::Dictionary) -> Vec<u8> {
    embedded_pdf(|d, p| {
        let a = d.add_object(action);
        let annot = d.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","A"=>a});
        d.get_dictionary_mut(p)
            .unwrap()
            .set("Annots", vec![annot.into()]);
    })
}

#[test]
fn ac3_pdf_roles() {
    blocked(vec![
        (
            "catalog.pdf",
            embedded_pdf(|d, _| d.catalog_mut().unwrap().set("Invented", 1)),
        ),
        (
            "tree.pdf",
            embedded_pdf(|d, _| {
                let pages = d
                    .catalog()
                    .unwrap()
                    .get(b"Pages")
                    .unwrap()
                    .as_reference()
                    .unwrap();
                d.get_dictionary_mut(pages).unwrap().set("Invented", 1)
            }),
        ),
        (
            "page.pdf",
            embedded_pdf(|d, p| d.get_dictionary_mut(p).unwrap().set("Invented", 1)),
        ),
        (
            "outlines.pdf",
            embedded_pdf(|d, _| {
                d.catalog_mut()
                    .unwrap()
                    .set("Outlines", dictionary! {"Invented"=>1})
            }),
        ),
        (
            "names.pdf",
            embedded_pdf(|d, _| {
                d.catalog_mut()
                    .unwrap()
                    .set("Names", dictionary! {"Dests"=>dictionary!{"Invented"=>1}})
            }),
        ),
        (
            "link.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p).unwrap().set(
                    "Annots",
                    vec![Object::Dictionary(
                        dictionary! {"Subtype"=>"Link","Invented"=>1},
                    )],
                )
            }),
        ),
        (
            "annot.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p).unwrap().set(
                    "Annots",
                    vec![Object::Dictionary(dictionary! {"Subtype"=>"Invented"})],
                )
            }),
        ),
        (
            "form.pdf",
            embedded_pdf(|d, _| d.catalog_mut().unwrap().set("AcroForm", dictionary! {})),
        ),
        (
            "layers.pdf",
            embedded_pdf(|d, _| d.catalog_mut().unwrap().set("OCProperties", dictionary! {})),
        ),
        (
            "resource.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p)
                    .unwrap()
                    .set("Resources", dictionary! {"Invented"=>dictionary!{}})
            }),
        ),
        (
            "object.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p).unwrap().set(
                    "Resources",
                    dictionary! {"XObject"=>dictionary!{"Im1"=>dictionary!{"Subtype"=>"Invented"}}},
                )
            }),
        ),
    ]);
}

#[test]
fn ac3_pdf_actions() {
    let bad = dictionary! {"S"=>"Invented"};
    blocked(vec![
        ("action.pdf", annotation(bad.clone())),
        (
            "launch.pdf",
            annotation(dictionary! {"S"=>"Launch","F"=>Object::string_literal(MARK)}),
        ),
        (
            "script.pdf",
            annotation(dictionary! {"S"=>"JavaScript","JS"=>Object::string_literal(MARK)}),
        ),
        (
            "remote.pdf",
            annotation(dictionary! {"S"=>"GoToR","F"=>Object::string_literal(MARK)}),
        ),
        (
            "file.pdf",
            annotation(
                dictionary! {"S"=>"URI","URI"=>Object::string_literal("file:///PRIVATE_MARKER")},
            ),
        ),
        (
            "next.pdf",
            annotation(
                dictionary! {"S"=>"URI","URI"=>Object::string_literal("mailto:test@example.invalid"),"Next"=>vec![Object::Dictionary(bad.clone())]},
            ),
        ),
        (
            "open.pdf",
            embedded_pdf(|d, _| {
                d.catalog_mut().unwrap().set(
                    "OpenAction",
                    dictionary! {"S"=>"JavaScript","JS"=>Object::string_literal(MARK)},
                )
            }),
        ),
        (
            "additional.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p)
                    .unwrap()
                    .set("AA", dictionary! {"O"=>bad.clone()})
            }),
        ),
        (
            "outline.pdf",
            embedded_pdf(|d, _| {
                d.catalog_mut()
                    .unwrap()
                    .set("Outlines", dictionary! {"First"=>dictionary!{"A"=>bad}})
            }),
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

fn body(name: &str, data: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    use std::io::Read;
    let mut parts = std::collections::BTreeMap::new();
    if name.ends_with(".pdf") {
        let doc = Document::load_mem(data).unwrap();
        for (index, page) in doc.get_pages() {
            let content = doc.get_page_content(page).unwrap();
            assert!(!content.is_empty());
            parts.insert(index.to_string(), content);
        }
    } else {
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
        "pypdf.pdf",
        "reportlab.pdf",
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
        assert!(body(name, &source) == body(name, &cleaned), "{name}");
    }
}

#[test]
fn recognized_links_and_internal_destinations_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pdf = embedded_pdf(|d, p| {
        let dest = vec![Object::Reference(p), Object::from("Fit")];
        let go = d.add_object(dictionary! {"S"=>"GoTo","D"=>dest.clone()});
        let uri=d.add_object(dictionary!{"S"=>"URI","URI"=>Object::string_literal("HTTPS://example.invalid/"),"Next"=>vec![go.into()]});
        let link=d.add_object(dictionary!{"Type"=>"Annot","Subtype"=>"Link","P"=>p,"A"=>uri,"Rect"=>vec![0.into(),0.into(),5.into(),5.into()]});
        let page = d.get_dictionary_mut(p).unwrap();
        page.set("Annots", vec![link.into()]);
        page.set("AA", dictionary! {"O"=>go});
        let tree = d.add_object(
            dictionary! {"Names"=>vec![Object::string_literal("first"),Object::Array(dest)]},
        );
        let outlines = d.new_object_id();
        let item = d.add_object(
            dictionary! {"Parent"=>outlines,"Title"=>Object::string_literal("First"),"A"=>go},
        );
        d.objects.insert(
            outlines,
            dictionary! {"Type"=>"Outlines","First"=>item,"Last"=>item,"Count"=>1}.into(),
        );
        let root = d.catalog_mut().unwrap();
        root.set("Outlines", outlines);
        root.set("Names", dictionary! {"Dests"=>tree});
        root.set("OpenAction", uri);
    });
    for (name, data) in [
        ("links.pdf", pdf),
        (
            "http.docx",
            link("hyperlink", "HTTP://example.invalid/", "External"),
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
        assert!(body(name, &data) == body(name, &copy));
        if name.ends_with(".pdf") {
            let doc = Document::load_mem(&copy).unwrap();
            let first = doc
                .catalog()
                .unwrap()
                .get_deref(b"OpenAction", &doc)
                .unwrap()
                .as_dict()
                .unwrap();
            assert_eq!(
                first.get(b"URI").unwrap().as_str().unwrap(),
                b"HTTPS://example.invalid/"
            );
            assert!(first.has(b"Next"));
        }
    }
}

#[test]
fn ac3_declared_parts_and_nested_objects() {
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
        (
            "bad-action-key.pdf",
            annotation(
                dictionary! {"S"=>"URI","URI"=>Object::string_literal("https://example.invalid/"),"Invented"=>1},
            ),
        ),
        (
            "bad-outline-item.pdf",
            embedded_pdf(|d, _| {
                d.catalog_mut().unwrap().set(
                    "Outlines",
                    dictionary! {"First"=>dictionary!{"Invented"=>1}},
                )
            }),
        ),
        (
            "bad-font.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p).unwrap().set(
                    "Resources",
                    dictionary! {"Font"=>dictionary!{"F1"=>dictionary!{"Subtype"=>"Invented"}}},
                )
            }),
        ),
        (
            "bad-xobject.pdf",
            embedded_pdf(|d, p| {
                let object = d.add_object(Stream::new(
                    dictionary! {"Type"=>"XObject","Subtype"=>"Invented"},
                    vec![],
                ));
                d.get_dictionary_mut(p).unwrap().set(
                    "Resources",
                    dictionary! {"XObject"=>dictionary!{"Item"=>object}},
                );
            }),
        ),
        (
            "bad-procedure.pdf",
            embedded_pdf(|d, p| {
                d.get_dictionary_mut(p).unwrap().set(
                    "Resources",
                    dictionary! {"ProcSet"=>vec![Object::from("Invented")]},
                )
            }),
        ),
    ]);
}
