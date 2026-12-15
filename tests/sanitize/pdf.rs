use super::coverage::blocked;
use super::*;
use lopdf::{Document, Object, Stream, dictionary};

fn pdf(extra: lopdf::Dictionary) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let contents = doc.add_object(Stream::new(dictionary! {}, b"0 0 10 10 re f".to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => contents,
        "MediaBox" => vec![0.into(),0.into(),100.into(),100.into()]
    });
    doc.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>vec![page.into()],"Count"=>1}.into(),
    );
    let info = doc.add_object(
        dictionary! {"Author"=>Object::string_literal(MARK),MARK=>Object::string_literal(MARK)},
    );
    let metadata = doc.add_object(Stream::new(
        dictionary! {"Type"=>"Metadata","Subtype"=>"XML"},
        MARK.as_bytes().to_vec(),
    ));
    let mut root = dictionary! {"Type"=>"Catalog","Pages"=>pages,"Metadata"=>metadata};
    for (k, v) in extra.iter() {
        root.set(k.clone(), v.clone());
    }
    let id = doc.add_object(root);
    doc.trailer.set("Root", id);
    doc.trailer.set("Info", info);
    let mut out = vec![];
    doc.save_to(&mut out).unwrap();
    out
}

// Keep normal document properties empty so each refusal stands on its own.
fn embedded_pdf(edit: impl FnOnce(&mut Document, lopdf::ObjectId)) -> Vec<u8> {
    let mut doc = Document::load_mem(&pdf(dictionary! {})).unwrap();
    doc.trailer.remove(b"Info");
    doc.catalog_mut().unwrap().remove(b"Metadata");
    doc.prune_objects();
    let page = doc.get_pages()[&1];
    edit(&mut doc, page);
    let mut bytes = vec![];
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn image_pdf(bytes: Vec<u8>, filter: Object) -> Vec<u8> {
    embedded_pdf(|doc, page| {
        let image = doc.add_object(Stream::new(
            dictionary! {
                "Type"=>"XObject","Subtype"=>"Image","Filter"=>filter,
                "Width"=>4,"Height"=>4,"BitsPerComponent"=>8,"ColorSpace"=>"DeviceRGB"
            },
            bytes,
        ));
        doc.get_dictionary_mut(page).unwrap().set(
            "Resources",
            dictionary! {"XObject"=>dictionary!{"Im1"=>image}},
        );
    })
}

#[test]
fn pdf_secondary_metadata_blocks_publication() {
    let attachment = embedded_pdf(|doc, _| {
        let stream = doc.add_object(Stream::new(
            dictionary! {"Type"=>"EmbeddedFile"},
            MARK.as_bytes().to_vec(),
        ));
        let file = doc.add_object(dictionary! {
            "Type" => "Filespec", "F" => Object::string_literal(MARK), "EF" => dictionary!{"F" => stream}
        });
        let names = vec![Object::string_literal(MARK), file.into()];
        doc.catalog_mut().unwrap().set(
            "Names",
            dictionary! {"EmbeddedFiles"=>dictionary!{"Names"=>names}},
        );
    });
    let piece = embedded_pdf(|doc, page| {
        doc.get_dictionary_mut(page).unwrap().set(
            "PieceInfo",
            dictionary! {"App"=>dictionary!{"Private"=>Object::string_literal(MARK)}},
        );
    });
    assert_refused(vec![
        ("attached.pdf", attachment, "attachments"),
        ("piece.pdf", piece, "piece_info"),
        (
            "wrapped.pdf",
            image_pdf(
                jpeg(true),
                vec![Object::from("ASCII85Decode"), Object::from("DCTDecode")].into(),
            ),
            "unchecked",
        ),
        (
            "scan.pdf",
            image_pdf(jpeg(true), "DCTDecode".into()),
            "embedded_metadata",
        ),
        (
            "array.pdf",
            image_pdf(jpeg(true), vec![Object::from("DCTDecode")].into()),
            "embedded_metadata",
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
fn ac2_pdf_roles() {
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
fn ac2_pdf_actions() {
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
fn ac2_pdf_nested_role_keys() {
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
fn metadata_aliases_are_refused_before_publication() {
    let shared = |scope: &str| {
        embedded_pdf(|doc, page| {
            let stream = doc.add_object(Stream::new(dictionary! {}, MARK.as_bytes().to_vec()));
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Contents", stream);
            match scope {
                "catalog" => doc.catalog_mut().unwrap().set("Metadata", stream),
                "page" => doc
                    .get_dictionary_mut(page)
                    .unwrap()
                    .set("Metadata", stream),
                "trailer" => doc.trailer.set("Invented", stream),
                "form" => {
                    let form = doc.add_object(Stream::new(
                        dictionary! {
                            "Type"=>"XObject","Subtype"=>"Form","Metadata"=>stream
                        },
                        b"q Q".to_vec(),
                    ));
                    doc.get_dictionary_mut(page)
                        .unwrap()
                        .set("Resources", dictionary! {"XObject"=>dictionary!{"X"=>form}});
                }
                _ => unreachable!(),
            }
        })
    };
    let info = |nested| {
        embedded_pdf(|doc, _| {
            let title = doc.add_object(Object::string_literal(MARK));
            let id = doc.add_object(dictionary! {"Title"=>title});
            doc.trailer.set("Info", id);
            let bookmark = if nested {
                doc.add_object(dictionary! {"Title"=>title})
            } else {
                id
            };
            doc.catalog_mut()
                .unwrap()
                .set("Outlines", dictionary! {"First"=>bookmark});
        })
    };
    blocked(vec![
        ("catalog.pdf", shared("catalog")),
        ("page.pdf", shared("page")),
        ("form.pdf", shared("form")),
        ("trailer.pdf", shared("trailer")),
        ("info.pdf", info(false)),
        ("info-value.pdf", info(true)),
    ]);
}

// Resource names are user-defined. A font called Metadata is not an XMP edge.
#[test]
fn pdf_named_resources_survive_xmp_removal() {
    let data = embedded_pdf(|doc, page| {
        let font =
            doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
        let xmp = doc.add_object(Stream::new(dictionary! {}, MARK.as_bytes().to_vec()));
        doc.catalog_mut().unwrap().set("Metadata", xmp);
        doc.get_dictionary_mut(page).unwrap().set(
            "Resources",
            dictionary! {"Font"=>dictionary!{"Metadata"=>font}},
        );
    });
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("font.pdf"), data).unwrap();
    let bytes = round_trip(tmp.path(), "font.pdf", "xmp");
    let doc = Document::load_mem(&bytes).unwrap();
    let page = doc.get_dictionary(doc.get_pages()[&1]).unwrap();
    let fonts = page
        .get_deref(b"Resources", &doc)
        .unwrap()
        .as_dict()
        .unwrap()
        .get_deref(b"Font", &doc)
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(fonts.has(b"Metadata"));
}

// Keep xref offsets correct even when inserting bytes before the first object
// or between tokens. The body deliberately contains PDF delimiters.
const BODY: &str = "q\n% body endstream endobj %%EOF\nQ";
fn classic(header: &str, gap: &str, catalog: &str, array: &str, extra: &str) -> Vec<u8> {
    let mut bytes = format!("%PDF-1.5{header}\n").into_bytes();
    let mut offsets = vec![];
    for object in [
        format!("<< /Type /Catalog {catalog} /Pages 2 0 R >>"),
        format!("<< /Type /Pages /Kids [ {array} 3 0 R ] /Count 1 >>"),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 50 50] /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{BODY}\nendstream", BODY.len()),
    ] {
        if offsets.len() == 1 {
            bytes.extend(gap.as_bytes());
        }
        offsets.push(bytes.len());
        writeln!(bytes, "{} 0 obj\n{object}\nendobj", offsets.len()).unwrap();
    }
    let start = bytes.len();
    writeln!(bytes, "xref\n0 5\n0000000000 65535 f ").unwrap();
    for off in offsets {
        writeln!(bytes, "{off:010} 00000 n ").unwrap();
    }
    write!(
        bytes,
        "trailer\n<< /Size 5 /Root 1 0 R {extra} >>\nstartxref\n{start}\n%%EOF"
    )
    .unwrap();
    bytes
}

fn pages(bytes: &[u8]) -> Vec<Vec<u8>> {
    let doc = Document::load_mem(bytes).unwrap();
    let pages: Vec<_> = doc
        .get_pages()
        .values()
        .map(|&page| {
            let content = doc.get_page_content(page).unwrap();
            assert!(!content.is_empty());
            content
        })
        .collect();
    assert!(!pages.is_empty());
    pages
}

fn discarded(data: Vec<u8>, marker: &[u8]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let contains = |b: &[u8]| b.windows(marker.len()).any(|s| s == marker);
    assert!(contains(&data));
    fs::write(root.join("file.pdf"), &data).unwrap();
    let before = run(root, &["inspect", "file.pdf"], true);
    assert_eq!(before["clean"], false);
    assert_eq!(before["refusals"], serde_json::json!([]));
    assert!(before["fields"]["container_data"].as_u64().unwrap_or(0) > 0);
    let result = run(root, &["strip", "file.pdf", "-o", "copy.pdf"], true);
    assert_eq!(result["removed"], before["fields"]);
    assert_eq!(result["clean"], true);
    let copy = fs::read(root.join("copy.pdf")).unwrap();
    assert!(!contains(&copy));
    assert_eq!(run(root, &["inspect", "copy.pdf"], true)["clean"], true);
    assert_eq!(
        Sha256::digest(&data),
        Sha256::digest(fs::read(root.join("file.pdf")).unwrap())
    );
    assert_eq!(pages(&copy), vec![BODY.as_bytes().to_vec()]);
    assert_eq!(copy.windows(9).filter(|w| *w == b"startxref").count(), 1);
}

#[test]
fn ac2_header_line() {
    discarded(classic(MARK, "", "", "", ""), MARK.as_bytes());
}

#[test]
fn ac2_long_binary_marker() {
    let mut data = classic("\n%1234567", "", "", "", "");
    let marker = [234, 239, 242, 253, 190, 228, 187];
    data[10..17].copy_from_slice(&marker);
    discarded(data, &marker);
}

#[test]
fn ac2_comment_between_objects() {
    discarded(
        classic("", "% PRIVATE_MARKER\n", "", "", ""),
        MARK.as_bytes(),
    );
}

#[test]
fn ac2_comment_in_dictionary() {
    discarded(
        classic("", "", "% PRIVATE_MARKER\r\n", "", ""),
        MARK.as_bytes(),
    );
}

#[test]
fn ac2_comment_in_array() {
    discarded(
        classic("", "", "", "% PRIVATE_MARKER\n", ""),
        MARK.as_bytes(),
    );
}

#[test]
fn ac2_unreachable_object() {
    discarded(
        classic("", "9 0 obj\n(PRIVATE_MARKER)\nendobj\n", "", "", ""),
        MARK.as_bytes(),
    );
}

#[test]
fn ac2_indexed_orphan() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = embedded_pdf(|doc, _| {
        doc.add_object(Object::string_literal(MARK));
    });
    fs::write(tmp.path().join("orphan.pdf"), bytes).unwrap();
    assert_eq!(
        run(tmp.path(), &["inspect", "orphan.pdf"], true)["fields"]["container_data"],
        1
    );
    round_trip(tmp.path(), "orphan.pdf", "container_data");
}

#[test]
fn ac2_incremental_update() {
    let old = classic("", "", "/Lang (PRIVATE_MARKER)", "", "");
    let doc = Document::load_mem(&old).unwrap();
    let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let mut update = lopdf::IncrementalDocument::create_from(old, doc);
    update
        .new_document
        .objects
        .insert(root, dictionary! {"Type"=>"Catalog","Pages"=>(2,0)}.into());
    let mut data = vec![];
    update.save_to(&mut data).unwrap();
    assert_eq!(data.windows(9).filter(|w| *w == b"startxref").count(), 2);
    discarded(data, MARK.as_bytes());
}

#[test]
fn ac2_trailer_and_boundaries() {
    let data = classic("", "", "", "", "");
    discarded(
        classic("", "", "", "", "/Invented (PRIVATE_MARKER)"),
        MARK.as_bytes(),
    );
    discarded([MARK.as_bytes(), &data].concat(), MARK.as_bytes());
    discarded(
        [data.as_slice(), MARK.repeat(128).as_bytes()].concat(),
        MARK.as_bytes(),
    );
    discarded(
        classic("", "", "", "", "% PRIVATE_MARKER\n"),
        MARK.as_bytes(),
    );
}

#[test]
fn ac2_stream_filters() {
    blocked(vec![
        ("invented.pdf", image_pdf(jpeg(false), "Invented".into())),
        ("jpeg2000.pdf", image_pdf(jpeg(false), "JPXDecode".into())),
        ("abbreviated.pdf", image_pdf(jpeg(false), "DCT".into())),
        (
            "filter-chain.pdf",
            image_pdf(
                jpeg(false),
                vec![Object::from("FlateDecode"), Object::from("DCTDecode")].into(),
            ),
        ),
    ]);
}

#[test]
fn clean_strings_and_streams_are_not_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = classic("", "", "/Lang (in % (a) string)", "", "");
    fs::write(root.join("clean.pdf"), &data).unwrap();
    assert_eq!(run(root, &["inspect", "clean.pdf"], true)["clean"], true);
    run(root, &["strip", "clean.pdf", "-o", "copy.pdf"], true);
    let copy = fs::read(root.join("copy.pdf")).unwrap();
    assert_eq!(pages(&copy), vec![BODY.as_bytes().to_vec()]);
    assert_eq!(
        Document::load_mem(&copy)
            .unwrap()
            .catalog()
            .unwrap()
            .get(b"Lang")
            .unwrap()
            .as_str()
            .unwrap(),
        b"in % (a) string"
    );
}

#[test]
fn ac1_trailer_fields_and_verified_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = classic(
        "",
        "",
        "",
        "",
        "/Info << /Author (PRIVATE_MARKER) >> /ID [(PRIVATE_MARKER)(PRIVATE_MARKER)]",
    );
    fs::write(root.join("sample.PDF"), &data).unwrap();
    assert_eq!(
        run(root, &["inspect", "sample.PDF"], true)["fields"],
        serde_json::json!({"author":1,"document_id":1})
    );
    let copy = round_trip(root, "sample.PDF", "author");
    let doc = Document::load_mem(&copy).unwrap();
    assert!(!doc.trailer.has(b"Info") && !doc.trailer.has(b"ID"));
    assert_eq!(pages(&copy), pages(&data));
}

#[test]
fn ac3_producer_pdfs() {
    for (name, bytes) in [
        (
            "pypdf.pdf",
            include_bytes!("../fixtures/sanitize/pypdf.pdf").as_slice(),
        ),
        (
            "reportlab.pdf",
            include_bytes!("../fixtures/sanitize/reportlab.pdf").as_slice(),
        ),
        (
            "quartz.pdf",
            include_bytes!("../fixtures/sanitize/quartz.pdf").as_slice(),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(name), bytes).unwrap();
        let before = run(dir.path(), &["inspect", name], true);
        assert_eq!(before["fields"]["author"], 1, "{name}");
        let copy = round_trip(dir.path(), name, "author");
        assert_eq!(pages(bytes), pages(&copy), "{name}");
    }
}
