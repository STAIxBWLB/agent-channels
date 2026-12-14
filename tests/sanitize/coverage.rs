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
        for (id, object) in &doc.objects {
            if let Ok(dict) = object.as_dict() {
                for key in ["FontFile", "FontFile2", "FontFile3", "ToUnicode"] {
                    if dict.has(key.as_bytes()) {
                        let stream = dict
                            .get_deref(key.as_bytes(), &doc)
                            .unwrap()
                            .as_stream()
                            .unwrap();
                        parts.insert(format!("{key}-{}", id.0), stream.content.clone());
                    }
                }
            }
        }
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
        "quartz.pdf",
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
        let original = body(name, &source);
        let copy = body(name, &cleaned);
        assert!(original.keys().eq(copy.keys()), "{name}");
        if matches!(name, "quartz.pdf" | "reportlab.pdf") {
            assert!(original.keys().any(|key| key.starts_with("FontFile2-")));
            assert!(original.keys().any(|key| key.starts_with("ToUnicode-")));
        }
        for (member, data) in original {
            let after = &copy[&member];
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
        assert!(body(name, &copy) == body(name, &source("")), "{name}");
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

// Start with a single supported graph. Each mutation changes exactly one key
// on a reachable dictionary or stream, retaining all required types and edges.
fn pdf_with_roles(inject: Option<&str>) -> Vec<u8> {
    embedded_pdf(|doc, page| {
        let destination = doc.add_object(dictionary! {"D"=>vec![page.into(),Object::from("Fit")]});
        let names = doc.add_object(dictionary! {"Dests"=>dictionary!{
            "Names"=>vec![Object::string_literal("top"),destination.into()]
        }});
        let additional = doc.add_object(
            dictionary! {"O"=>dictionary!{"S"=>"GoTo","D"=>Object::string_literal("top")}},
        );
        let font =
            doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
        let image = doc.add_object(Stream::new(
            dictionary! {
                "Type"=>"XObject","Subtype"=>"Image","ColorSpace"=>"DeviceGray",
                "Width"=>1,"Height"=>1,"BitsPerComponent"=>8
            },
            vec![128],
        ));
        let form=doc.add_object(Stream::new(dictionary!{
            "Type"=>"XObject","Subtype"=>"Form","BBox"=>vec![0.into(),0.into(),1.into(),1.into()]
        },b"q Q".to_vec()));
        let metadata = doc.add_object(Stream::new(
            dictionary! {"Type"=>"Metadata","Subtype"=>"XML"},
            b"<xmp/>".to_vec(),
        ));
        let trans = doc.add_object(dictionary! {});
        doc.catalog_mut().unwrap().set("Names", names);
        doc.catalog_mut().unwrap().set("Metadata", metadata);
        let dict = doc.get_dictionary_mut(page).unwrap();
        dict.set("AA", additional);
        dict.set("Trans", trans);
        dict.set(
            "Resources",
            dictionary! {
                "Font"=>dictionary!{"F1"=>font},"XObject"=>dictionary!{"Im1"=>image,"Fm1"=>form}
            },
        );
        let content = dict.get(b"Contents").unwrap().as_reference().unwrap();
        if let Some(role) = inject {
            let id = match role {
                "Names" => names,
                "NamedDestination" => destination,
                "Additional" => additional,
                "Font" => font,
                "Image" => image,
                "Form" => form,
                "Metadata" => metadata,
                "Content" => content,
                "Trans" => trans,
                _ => unreachable!(),
            };
            let dict = match doc.get_object_mut(id).unwrap() {
                Object::Dictionary(d) => d,
                Object::Stream(s) => &mut s.dict,
                _ => unreachable!(),
            };
            dict.set("Invented", Object::string_literal(MARK));
        }
    })
}

#[test]
fn ac3_pdf_nested_role_keys() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("control.pdf"), pdf_with_roles(None)).unwrap();
    round_trip(dir.path(), "control.pdf", "xmp");
    for role in [
        "Names",
        "NamedDestination",
        "Additional",
        "Font",
        "Image",
        "Form",
        "Metadata",
        "Content",
        "Trans",
    ] {
        blocked(vec![(&format!("{role}.pdf"), pdf_with_roles(Some(role)))]);
    }
}

#[test]
fn default_template_previews_and_printer_settings_block_publication() {
    let fixture = |name| {
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/sanitize")
                .join(name),
        )
        .unwrap()
    };
    assert_refused(vec![
        ("default.docx", fixture("default.docx"), "unchecked"),
        ("default.pptx", fixture("default.pptx"), "embedded_metadata"),
        ("printer.pptx", fixture("default.pptx"), "unchecked"),
        ("default-poi.pptx", fixture("default-poi.pptx"), "unchecked"),
    ]);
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
        let cleaned = body(name, &fs::read(root.join(dest)).unwrap());
        let xml = std::str::from_utf8(&cleaned[part]).unwrap();
        assert!(xml.contains(preserved) && !xml.contains(MARK));
        if name.ends_with("docx") {
            assert_eq!(
                cleaned["word/document.xml"],
                body(name, &data)["word/document.xml"]
            );
        }
        assert!(fs::read(root.join(name)).unwrap() == data);
    }
}

#[test]
fn tagged_pdf_with_composite_font_and_graphics() {
    let sample = |unknown: bool| {
        embedded_pdf(|doc, page| {
            // Use a real embedded subset and Unicode map, then exercise the CID
            // dictionary and width-array forms independently of text rendering.
            let ttf =
                Document::load_mem(include_bytes!("../fixtures/sanitize/reportlab.pdf")).unwrap();
            let stream = |key: &[u8]| {
                ttf.objects
                    .values()
                    .find_map(|o| {
                        o.as_dict()
                            .ok()?
                            .get_deref(key, &ttf)
                            .ok()?
                            .as_stream()
                            .ok()
                    })
                    .unwrap()
                    .clone()
            };
            let program = doc.add_object(stream(b"FontFile2"));
            let unicode = doc.add_object(stream(b"ToUnicode"));
            let mut descriptor =
                dictionary! {"Type"=>"FontDescriptor","FontName"=>"Subset","FontFile2"=>program};
            if unknown {
                descriptor.set("Invented", Object::string_literal(MARK));
            }
            let descriptor = doc.add_object(descriptor);
            let cid=doc.add_object(dictionary!{
            "Type"=>"Font","Subtype"=>"CIDFontType2","BaseFont"=>"Subset","FontDescriptor"=>descriptor,
            "CIDSystemInfo"=>dictionary!{"Registry"=>Object::string_literal("Adobe"),"Ordering"=>Object::string_literal("Identity"),"Supplement"=>0},
            "CIDToGIDMap"=>"Identity","DW"=>1000,"W"=>vec![1.into(),Object::Array(vec![900.into(),920.into()])]
        });
            let font = doc.add_object(dictionary! {
                "Type"=>"Font","Subtype"=>"Type0","Encoding"=>"Identity-H","BaseFont"=>"Subset",
                "DescendantFonts"=>vec![cid.into()],"ToUnicode"=>unicode
            });
            let shading=doc.add_object(dictionary!{
            "ShadingType"=>2,"ColorSpace"=>"DeviceGray","Coords"=>vec![0.into(),0.into(),1.into(),1.into()],
            "Function"=>dictionary!{"FunctionType"=>2,"N"=>1,"Domain"=>vec![0.into(),1.into()]}
        });
            let tree = doc.new_object_id();
            let entry = doc.add_object(
                dictionary! {"Type"=>"StructElem","S"=>"P","P"=>tree,"Pg"=>page,"K"=>0},
            );
            doc.objects.insert(tree,dictionary!{
            "Type"=>"StructTreeRoot","K"=>vec![entry.into()],
            "ParentTree"=>dictionary!{"Nums"=>vec![0.into(),Object::Array(vec![entry.into()])]}
        }.into());
            let catalog = doc.catalog_mut().unwrap();
            catalog.set("StructTreeRoot", tree);
            catalog.set("Lang", Object::string_literal("ko-KR"));
            catalog.set("MarkInfo", dictionary! {"Marked"=>true});
            catalog.set("ViewerPreferences", dictionary! {"DisplayDocTitle"=>true});
            let page = doc.get_dictionary_mut(page).unwrap();
            page.set("StructParents", 0);
            page.set(
                "Group",
                dictionary! {"Type"=>"Group","S"=>"Transparency","CS"=>"DeviceRGB"},
            );
            page.set("Resources",dictionary!{
            "Shading"=>dictionary!{"S1"=>shading},
            "Pattern"=>dictionary!{"P1"=>dictionary!{"Type"=>"Pattern","PatternType"=>2,"Shading"=>shading}},
            "Font"=>dictionary!{"F1"=>font}
        });
        })
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bytes = sample(false);
    fs::write(root.join("tagged.pdf"), &bytes).unwrap();
    assert_eq!(
        run(root, &["strip", "tagged.pdf", "-o", "copy.pdf"], true)["clean"],
        true
    );
    assert!(
        body("tagged.pdf", &bytes) == body("copy.pdf", &fs::read(root.join("copy.pdf")).unwrap())
    );
    blocked(vec![("descriptor.pdf", sample(true))]);
}

#[test]
fn ac3_pdf_trailer_and_file_boundaries() {
    let clean = embedded_pdf(|_, _| {});
    let trailer = embedded_pdf(|doc, _| {
        doc.trailer.set("Invented", Object::string_literal(MARK));
    });
    let classic = embedded_pdf(|doc, _| {
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        doc.trailer.set("Invented", Object::string_literal(MARK));
    });
    let temp = tempfile::tempdir().unwrap();
    for eol in [b"".as_slice(), b"\n", b"\r", b"\r\n"] {
        fs::write(
            temp.path().join("clean.pdf"),
            [clean.as_slice(), eol].concat(),
        )
        .unwrap();
        assert_eq!(
            run(temp.path(), &["inspect", "clean.pdf"], true)["clean"],
            true
        );
    }
    blocked(vec![
        ("trailer.pdf", trailer),
        ("classic.pdf", classic),
        ("prefix.pdf", [MARK.as_bytes(), &clean].concat()),
        ("suffix.pdf", [clean.as_slice(), MARK.as_bytes()].concat()),
        ("second-eof.pdf", [clean.as_slice(), b"\nX\n%%EOF"].concat()),
    ]);
}

// Put the extra field on the last member. Local and central headers have
// independent lengths, so test each in isolation as well as both together.
fn with_zip_extras(local: bool, central: bool) -> Vec<u8> {
    let mut bytes = office_parts("docx", "", "", &[]);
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
    let mut mismatch = with_zip_extras(false, false);
    mismatch[30] = b'X'; // First local member name only.
    blocked(vec![
        ("mismatch.docx", mismatch),
        ("local.docx", with_zip_extras(true, false)),
        ("central.docx", with_zip_extras(false, true)),
        ("both.docx", with_zip_extras(true, true)),
    ]);
}
