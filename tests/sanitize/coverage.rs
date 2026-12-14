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
