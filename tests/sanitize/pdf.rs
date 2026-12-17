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

fn encrypted() -> Vec<u8> {
    use lopdf::{EncryptionState, EncryptionVersion, Permissions};
    let mut doc = Document::load_mem(&pdf(dictionary! {})).unwrap();
    doc.trailer
        .set("ID", vec![Object::string_literal("fixture"); 2]);
    let state = EncryptionState::try_from(EncryptionVersion::V1 {
        document: &doc,
        owner_password: "owner",
        user_password: "",
        permissions: Permissions::empty(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    let mut bytes = vec![];
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn recognized_links_and_internal_destinations_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pdf = embedded_pdf(|d, p| {
        let dest = vec![Object::Reference(p), Object::from("Fit")];
        let go = d.add_object(dictionary! {"S"=>"GoTo","D"=>dest.clone()});
        let uri = d.add_object(dictionary! {
            "S" => "URI", "URI" => Object::string_literal("HTTPS://example.invalid/"),
            "Next" => vec![go.into()]
        });
        let link = d.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "P" => p, "A" => uri,
            "Rect" => vec![0.into(),0.into(),5.into(),5.into()]
        });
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
    fs::write(root.join("links.pdf"), &pdf).unwrap();
    assert_eq!(run(root, &["inspect", "links.pdf"], true)["clean"], true);
    run(root, &["strip", "links.pdf", "-o", "copy.pdf"], true);
    let copy = Document::load_mem(&fs::read(root.join("copy.pdf")).unwrap()).unwrap();
    let open = copy
        .catalog()
        .unwrap()
        .get_deref(b"OpenAction", &copy)
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(
        open.get(b"URI").unwrap().as_str().unwrap(),
        b"HTTPS://example.invalid/"
    );
    assert!(open.has(b"Next"));
}

#[test]
fn ambiguous_or_protected_files_do_not_publish() {
    let mut offset = classic("", "", "", "", "");
    let entry = offset.windows(10).position(|w| w == b"0000000009").unwrap();
    offset[entry + 9] = b'8';
    let mut length = classic("", "", "", "", "");
    let pos = length.windows(8).position(|w| w == b"/Length ").unwrap() + 8;
    length[pos] = b'1';
    let tmp = tempfile::tempdir().unwrap();
    for (name, data) in [
        ("offset.pdf", offset),
        ("length.pdf", length),
        ("unknown.pdf", classic("", "PRIVATE_MARKER", "", "", "")),
        (
            "duplicate.pdf",
            classic("", "", "/La#6Eg (a) /Lang (b)", "", ""),
        ),
        ("encrypted.pdf", encrypted()),
        (
            "signed.pdf",
            pdf(dictionary! {"Perms"=>dictionary!{"DocMDP"=>dictionary!{"Type"=>"Sig"}}}),
        ),
    ] {
        fs::write(tmp.path().join(name), &data).unwrap();
        run(tmp.path(), &["strip", name, "-o", "copy.pdf"], false);
        assert!(!tmp.path().join("copy.pdf").exists());
        assert_eq!(fs::read(tmp.path().join(name)).unwrap(), data);
    }
}

#[test]
fn inspected_jpeg_and_zip_members() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let source = image_pdf(jpeg(false), "DCTDecode".into());
    fs::write(root.join("image.pdf"), source).unwrap();
    assert_eq!(run(root, &["inspect", "image.pdf"], true)["clean"], true);
    run(root, &["strip", "image.pdf", "-o", "copy.pdf"], true);
    fs::write(
        root.join("outer.zip"),
        archive(&[("file.pdf", &pdf(dictionary! {}))]),
    )
    .unwrap();
    let report = run(root, &["inspect", "outer.zip"], true);
    assert_eq!(report["fields"]["author"], 1);
    assert_eq!(report["fields"]["xmp"], 1);
    assert_eq!(report["refusals"], serde_json::json!(["zip_container"]));
}

#[test]
fn fixed_header_and_comment_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut data = classic("\n%1234", "", "", "", "");
    data[10..14].copy_from_slice(&[147, 163, 172, 188]);
    for eol in [b"".as_slice(), b"\r", b"\n", b"\r\n"] {
        fs::write(root.join("input.pdf"), [data.as_slice(), eol].concat()).unwrap();
        assert_eq!(run(root, &["inspect", "input.pdf"], true)["clean"], true);
    }
    run(root, &["strip", "input.pdf", "-o", "copy.pdf"], true);
    let bytes = fs::read(root.join("copy.pdf")).unwrap();
    assert!(bytes.starts_with(b"%PDF-1.7\n%"));
    assert_eq!(bytes[10..14], Document::new().binary_mark);
    let mut comment = classic("", "", "", "", "");
    let end = comment.len() - 5;
    comment.splice(end..end, b"% PRIVATE_MARKER\n".iter().copied());
    discarded(comment, MARK.as_bytes());
}

#[test]
fn xref_stream_trailer_data_is_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let data = embedded_pdf(|doc, _| {
        let value = doc.add_object(Object::string_literal(MARK));
        doc.trailer.set("Invented", value);
    });
    fs::write(tmp.path().join("stream.pdf"), data).unwrap();
    let copy = round_trip(tmp.path(), "stream.pdf", "container_data");
    assert!(!Document::load_mem(&copy).unwrap().trailer.has(b"Invented"));
}

const CLASSIC: &[u8] = include_bytes!("../fixtures/sanitize/classic.pdf");
const MODERN: &[u8] = include_bytes!("../fixtures/sanitize/modern.pdf");
const INDIRECT: &[u8] = include_bytes!("../fixtures/sanitize/indirect.pdf");

#[test]
fn modern_and_classic_reports_and_page_hashes_match() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let content = Sha256::digest(b"0 0 20 20 re f");
    for (name, data) in [
        ("classic.pdf", CLASSIC),
        ("modern.pdf", MODERN),
        ("indirect.pdf", INDIRECT),
    ] {
        fs::write(root.join(name), data).unwrap();
        let report = run(root, &["inspect", name], true);
        assert_eq!(report["refusals"], serde_json::json!([]), "{name}");
        assert_eq!(
            report["fields"],
            serde_json::json!({"author":1,"producer":1,"document_id":1}),
            "{name}"
        );
        let copy = round_trip(root, name, "author");
        assert_eq!(pages(&copy).len(), 1);
        assert_eq!(Sha256::digest(&pages(&copy)[0]), content);
        assert_eq!(copy.windows(9).filter(|w| *w == b"startxref").count(), 1);
        assert!(copy.windows(5).any(|w| w == b"\nxref"));
        assert!(!copy.windows(7).any(|w| w == b"/ObjStm"));
    }
}

fn replace_once(data: &[u8], needle: &[u8], value: &[u8]) -> Vec<u8> {
    let i = data
        .windows(needle.len())
        .position(|v| v == needle)
        .unwrap();
    [&data[..i], value, &data[i + needle.len()..]].concat()
}

#[test]
fn indirect_length_must_be_a_unique_integer_in_this_revision() {
    let mut cases = vec![];
    for (name, value) in [
        ("negative.pdf", "-1"),
        ("reference.pdf", "6 0 R"),
        ("chain.pdf", "3 0 R"),
        ("real.pdf", "18.0"),
        ("duplicate.pdf", "18\nendobj\n6 0 obj\n18"),
    ] {
        cases.push((
            name,
            replace_once(
                INDIRECT,
                b"6 0 obj\n18",
                format!("6 0 obj\n{value}").as_bytes(),
            ),
            "indirect_length",
        ));
    }
    cases.push((
        "missing.pdf",
        replace_once(INDIRECT, b"Length 6", b"Length 9"),
        "indirect_length",
    ));
    assert_refused(cases);
}

#[test]
fn xref_and_stream_refusals_have_fixed_labels() {
    assert_refused(vec![
        (
            "width.pdf",
            replace_once(MODERN, b"/W [ 1 2 1 ]", b"/W [ 1 0 1 ]"),
            "xref_stream",
        ),
        (
            "predictor.pdf",
            replace_once(MODERN, b"/Predictor 12", b"/Predictor 19"),
            "xref_stream",
        ),
        (
            "columns.pdf",
            replace_once(MODERN, b"/Columns 4", b"/Columns 9"),
            "xref_stream",
        ),
        (
            "prev.pdf",
            replace_once(MODERN, b"/Size 8", b"/Size 8 /Prev 382"),
            "xref_stream",
        ),
        (
            "hybrid.pdf",
            classic("", "", "", "", "/XRefStm 9"),
            "xref_stream",
        ),
        (
            "first.pdf",
            replace_once(MODERN, b"/First 20", b"/First 99"),
            "object_stream",
        ),
        (
            "count.pdf",
            replace_once(MODERN, b"/N 4", b"/N 8"),
            "object_stream",
        ),
        (
            "corrupt.pdf",
            replace_once(MODERN, b"stream\n", b"stream\n!"),
            "object_stream",
        ),
        (
            "syntax.pdf",
            classic("", "PRIVATE_MARKER", "", "", ""),
            "pdf_structure",
        ),
    ]);
}

// Unfiltered records keep mutations independent of zlib. Slot zero of object
// stream 1 holds the catalog, with two /Index sections in the xref stream.
fn packed(header: &str, value: &str, extra: &str, slot: u16) -> Vec<u8> {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = [0u32; 7];
    let data = format!("{header}{value}");
    for (id, object) in [
        (
            1,
            format!(
                "<< /Type /ObjStm /N 1 /First {} /Length {} {extra} >>\nstream\n{data}\nendstream",
                header.len(),
                data.len()
            ),
        ),
        (3, "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".into()),
        (
            4,
            "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 50 50] /Contents 5 0 R >>".into(),
        ),
        (
            5,
            format!("<< /Length {} >>\nstream\n{BODY}\nendstream", BODY.len()),
        ),
    ] {
        offsets[id] = bytes.len() as u32;
        writeln!(bytes, "{id} 0 obj\n{object}\nendobj").unwrap();
    }
    let start = bytes.len();
    offsets[6] = start as u32;
    writeln!(bytes,"6 0 obj\n<< /Type /XRef /W [1 4 2] /Index [0 2 2 5] /Size 7 /Length 49 /Root 2 0 R >>\nstream").unwrap();
    for (id, offset) in offsets.into_iter().enumerate() {
        let (kind, position, generation) = match id {
            0 => (0, 0, u16::MAX),
            2 => (2, 1, slot),
            _ => (1, offset, 0),
        };
        bytes.push(kind);
        bytes.extend(position.to_be_bytes());
        bytes.extend(generation.to_be_bytes());
    }
    write!(bytes, "\nendstream\nendobj\nstartxref\n{start}\n%%EOF").unwrap();
    bytes
}

const CATALOG: &str = "<< /Type /Catalog /Pages 3 0 R >>";

#[test]
fn object_stream_members_use_the_same_reader_and_roles() {
    let catalog = |extra: &str| {
        packed(
            "2 0 ",
            &format!("<< /Type /Catalog /Pages 3 0 R {extra} >>"),
            "",
            0,
        )
    };
    discarded(catalog("% PRIVATE_MARKER\n"), MARK.as_bytes());
    assert_refused(vec![
        (
            "duplicate-key.pdf",
            catalog("/Pa#67es 3 0 R"),
            "object_stream",
        ),
        ("piece.pdf", catalog("/PieceInfo <<>>"), "piece_info"),
        ("signed.pdf", catalog("/Perms <<>>"), "signed"),
        ("unknown.pdf", catalog("/PRIVATE_MARKER 3"), "unchecked"),
        (
            "extra.pdf",
            packed("2 0 ", &format!("{CATALOG} null"), "", 0),
            "object_stream",
        ),
        (
            "nested.pdf",
            packed("2 0 ", "<< /Type /ObjStm >>", "", 0),
            "object_stream",
        ),
        (
            "extends.pdf",
            packed("2 0 ", CATALOG, "/Extends 1 0 R", 0),
            "object_stream",
        ),
        (
            "outside.pdf",
            packed("2 99999 ", CATALOG, "", 0),
            "object_stream",
        ),
        (
            "collision.pdf",
            packed("3 0 ", CATALOG, "", 0),
            "object_stream",
        ),
        ("self.pdf", packed("1 0 ", CATALOG, "", 0), "object_stream"),
        ("slot.pdf", packed("2 0 ", CATALOG, "", 1), "object_stream"),
        (
            "index.pdf",
            replace_once(&catalog(""), b"0 2 2 5", b"0 2 1 5"),
            "xref_stream",
        ),
    ]);
}

#[test]
fn lengths_and_member_slots_cannot_be_redefined_in_an_update() {
    fn update(mut data: Vec<u8>, id: usize, object: &str) -> Vec<u8> {
        let prev = String::from_utf8_lossy(&data)
            .rsplit_once("startxref\n")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let offset = data.len() + 1;
        writeln!(data, "\n{id} 0 obj\n{object}\nendobj").unwrap();
        let start = data.len();
        write!(data, "xref\n{id} 1\n{offset:010} 00000 n \ntrailer\n<< /Size 7 /Prev {prev} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF").unwrap();
        data
    }
    assert_refused(vec![
        (
            "changed.pdf",
            update(INDIRECT.to_vec(), 6, "17"),
            "indirect_length",
        ),
        (
            "prior.pdf",
            update(
                INDIRECT.to_vec(),
                5,
                "<< /Length 6 0 R >>\nstream\n012345678901234567\nendstream",
            ),
            "indirect_length",
        ),
        (
            "table.pdf",
            update(packed("2 0 ", CATALOG, "", 0), 2, CATALOG),
            "object_stream",
        ),
    ]);
}

#[test]
fn non_pdf_and_encrypted_data_do_not_get_a_structural_report() {
    let dir = tempfile::tempdir().unwrap();
    for bytes in [MARK.as_bytes().to_vec(), encrypted()] {
        fs::write(dir.path().join("input.pdf"), bytes).unwrap();
        run(dir.path(), &["inspect", "input.pdf"], false);
    }
}

#[test]
fn indirect_length_comments_and_false_definitions_are_accounted_for() {
    let with_value = |value: &str| {
        let data = replace_once(
            INDIRECT,
            b"6 0 obj\n18",
            format!("6 0 obj\n{value}").as_bytes(),
        );
        let xref = data.windows(6).position(|w| w == b"\nxref\n").unwrap() + 1;
        let start = data.windows(10).position(|w| w == b"startxref\n").unwrap();
        [
            &data[..start],
            format!("startxref\n{xref}\n%%EOF\n").as_bytes(),
        ]
        .concat()
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("input.pdf"), with_value("% PRIVATE_MARKER\n18")).unwrap();
    let report = run(root, &["inspect", "input.pdf"], true);
    assert_eq!(report["fields"]["container_data"], 1);
    let copy = round_trip(root, "input.pdf", "author");
    assert_eq!(pages(&copy), pages(CLASSIC));
    assert_refused(vec![
        (
            "string.pdf",
            with_value("(6 0 obj 18 endobj)"),
            "indirect_length",
        ),
        (
            "wrong-index.pdf",
            replace_once(INDIRECT, b"0000000389 00000 n", b"0000000388 00000 n"),
            "indirect_length",
        ),
    ]);
}

#[test]
fn xref_stream_update_can_retain_an_earlier_packed_catalog() {
    let mut data = packed("2 0 ", CATALOG, "", 0);
    let prev = data.windows(7).position(|w| w == b"6 0 obj").unwrap();
    let start = data.len() + 1;
    // A single type-1 record using the default type and generation.
    writeln!(data,"\n7 0 obj\n<< /Type /XRef /Prev {prev} /Root 2 0 R /Size 8 /W [0 4 0] /Index [7 1] /Length 4 /Extra (PRIVATE_MARKER) >>\nstream").unwrap();
    data.extend((start as u32).to_be_bytes());
    write!(data, "\nendstream\nendobj\nstartxref\n{start}\n%%EOF").unwrap();
    discarded(data, MARK.as_bytes());
}

const ALIAS: &[u8] = include_bytes!("../fixtures/sanitize/alias.pdf");

// The last stream has 7-byte records (/W [1 4 2]) starting with object 0.
fn alias_xref(data: &mut [u8], number: usize) -> &mut [u8] {
    let start = data.windows(8).rposition(|w| w == b"\nstream\n").unwrap() + 8;
    &mut data[start + 7 * number..][..7]
}

#[test]
fn compressed_alias_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("classic.pdf"), CLASSIC).unwrap();
    fs::write(root.join("alias.pdf"), ALIAS).unwrap();
    let expected = run(root, &["inspect", "classic.pdf"], true);
    let actual = run(root, &["inspect", "alias.pdf"], true);
    assert_eq!(actual["refusals"], serde_json::json!([]));
    assert_eq!(actual["fields"], expected["fields"]);
    let copy = round_trip(root, "alias.pdf", "author");
    assert_eq!(pages(&copy), pages(CLASSIC));
    assert_eq!(copy.windows(9).filter(|w| *w == b"startxref").count(), 1);
    assert!(copy.windows(5).any(|w| w == b"\nxref"));
    assert!(!copy.windows(7).any(|w| w == b"/ObjStm"));
    // Check the serialized copy, including the raw reference before dereferencing.
    let doc = Document::load_mem(&copy).unwrap();
    assert!(
        doc.objects
            .values()
            .all(|obj| !matches!(obj, Object::Reference(_)))
    );
    let resources = doc
        .get_dictionary((4, 0))
        .unwrap()
        .get(b"Resources")
        .unwrap();
    assert_eq!(resources.as_reference().unwrap(), (9, 0));
    let mut font = &doc.objects[&(9, 0)];
    for key in ["Font", "F1", "BaseFont"] {
        font = font.as_dict().unwrap().get(key.as_bytes()).unwrap();
    }
    assert_eq!(font.as_name().unwrap(), b"Helvetica");
    assert!(!doc.objects.contains_key(&(7, 0)));
    assert!(!doc.objects.contains_key(&(8, 0)));
    assert!(!doc.objects.contains_key(&(2, 0)));

    // Only compressed objects are required to have generation zero.
    let data = replace_once(ALIAS, b"2 0 obj", b"2 1 obj");
    let mut data = replace_once(&data, b"2 0 R", b"2 1 R");
    alias_xref(&mut data, 2)[6] = 1;
    fs::write(root.join("generation.pdf"), data).unwrap();
    round_trip(root, "generation.pdf", "author");
}

#[test]
fn strip_redirects_aliases_in_the_trailer_arrays_and_stream_dictionaries() {
    let mut input = Document::load_mem(CLASSIC).unwrap();
    let root = input.add_object(Object::Reference((1, 0)));
    let tree = input.add_object(Object::Reference((3, 0)));
    let contents = input.add_object(Object::Reference((5, 0)));
    let filter = input.add_object("FlateDecode");
    let filter_alias = input.add_object(Object::Reference(filter));
    input.trailer.set("Root", root);
    input.get_dictionary_mut((1, 0)).unwrap().set("Pages", tree);
    let page = input.get_dictionary_mut((4, 0)).unwrap();
    page.set("Parent", tree);
    page.set("Contents", vec![Object::Reference(contents)]);
    input
        .get_object_mut((5, 0))
        .unwrap()
        .as_stream_mut()
        .unwrap()
        .dict
        .set("Filter", filter_alias);

    let tmp = tempfile::tempdir().unwrap();
    input.save(tmp.path().join("edges.pdf")).unwrap();
    let copy = round_trip(tmp.path(), "edges.pdf", "author");
    let doc = Document::load_mem(&copy).unwrap();
    assert!(
        doc.objects
            .values()
            .all(|obj| !matches!(obj, Object::Reference(_)))
    );
    let reference = |value: &Object| value.as_reference().unwrap();
    assert_eq!(reference(doc.trailer.get(b"Root").unwrap()), (1, 0));
    assert_eq!(
        reference(doc.catalog().unwrap().get(b"Pages").unwrap()),
        (3, 0)
    );
    let page = doc.get_dictionary((4, 0)).unwrap();
    assert_eq!(reference(page.get(b"Parent").unwrap()), (3, 0));
    assert_eq!(
        reference(&page.get(b"Contents").unwrap().as_array().unwrap()[0]),
        (5, 0)
    );
    let stream = doc.objects[&(5, 0)].as_stream().unwrap();
    assert_eq!(reference(stream.dict.get(b"Filter").unwrap()), filter);
    assert_eq!(
        stream.content,
        input.objects[&(5, 0)].as_stream().unwrap().content
    );
}

#[test]
fn invalid_ordinary_aliases_are_not_rewritten() {
    let missing = embedded_pdf(|doc, page| {
        let alias = doc.add_object(Object::Reference((999, 0)));
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Resources", alias);
    });
    let chain = embedded_pdf(|doc, page| {
        let resources = doc.add_object(dictionary! {});
        let first = doc.add_object(Object::Reference(resources));
        let second = doc.add_object(Object::Reference(first));
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Resources", second);
    });
    let cycle = embedded_pdf(|doc, page| {
        let first = doc.new_object_id();
        let second = doc.add_object(Object::Reference(first));
        doc.objects.insert(first, Object::Reference(second));
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Resources", first);
    });
    assert_refused(vec![
        ("ordinary-chain.pdf", chain, "pdf_structure"),
        ("ordinary-cycle.pdf", cycle, "pdf_structure"),
        ("ordinary-missing.pdf", missing, "pdf_structure"),
    ]);
}

#[test]
fn invalid_compressed_aliases() {
    // Keep all offsets intact while changing only the alias edges.
    let members = |values: &[u8]| {
        let original = b"9 0 R\n2 0 R\n";
        assert_eq!(values.len(), original.len());
        replace_once(ALIAS, original, values)
    };
    let info = b"<< /Author (PRIVATE_MARKER) /Producer (pypdf) >>";
    let physical_alias = |data: &[u8], target| {
        let value = format!("{target} 0 R");
        replace_once(
            data,
            info,
            format!("{value:<width$}", width = info.len()).as_bytes(),
        )
    };
    let mut free = ALIAS.to_vec();
    alias_xref(&mut free, 2)[0] = 0;
    let inbound = physical_alias(&members(b"9 0 R\n9 0 R\n"), 7);
    // Neither packed alias refers to the malformed ordinary Info object.
    let unrelated = physical_alias(&members(b"9 0 R\n9 0 R\n"), 0);
    assert_refused(vec![
        ("chain.pdf", members(b"8 0 R\n2 0 R\n"), "object_stream"),
        (
            "physical-chain.pdf",
            physical_alias(ALIAS, 1),
            "object_stream",
        ),
        ("cycle.pdf", members(b"8 0 R\n7 0 R\n"), "object_stream"),
        ("self.pdf", members(b"7 0 R\n2 0 R\n"), "object_stream"),
        (
            "inbound-chain.pdf",
            replace_once(&inbound, b"/Info 8 0 R", b"/Info 2 0 R"),
            "object_stream",
        ),
        (
            "unrelated-stream.pdf",
            replace_once(&unrelated, b"/Info 8 0 R", b"/Info 2 0 R"),
            "pdf_structure",
        ),
        (
            "unreachable.pdf",
            replace_once(
                &members(b"7 0 R\n2 0 R\n"),
                b"/Resources 7 0 R",
                b"/Resources << >>",
            ),
            "object_stream",
        ),
        (
            "missing.pdf",
            packed("2 0 ", "9 0 R", "", 0),
            "object_stream",
        ),
        (
            "generation.pdf",
            members(b"9 0 R\n2 1 R\n"),
            "object_stream",
        ),
        (
            "packed-generation.pdf",
            members(b"9 1 R\n2 0 R\n"),
            "object_stream",
        ),
        ("container.pdf", members(b"6 0 R\n2 0 R\n"), "object_stream"),
        ("free.pdf", free, "object_stream"),
    ]);
}

#[test]
fn compressed_alias_targets_must_belong_to_the_same_revision() {
    let prev = ALIAS.windows(8).position(|w| w == b"10 0 obj").unwrap();
    let update = |target: u32| {
        let mut data = ALIAS.to_vec();
        let container = data.len() as u32;
        writeln!(data, "11 0 obj\n<< /Type /ObjStm /N 1 /First 5 /Length 10 >>\nstream\n12 0 {target} 0 R\nendstream\nendobj").unwrap();
        let start = data.len() as u32;
        writeln!(data, "13 0 obj\n<< /Type /XRef /Size 14 /Root 1 0 R /Info 12 0 R /Index [11 3] /W [1 4 1] /Length 18 /Prev {prev} >>\nstream").unwrap();
        for (kind, offset) in [(1, container), (2, 11), (1, start)] {
            data.push(kind);
            data.extend(offset.to_be_bytes());
            data.push(0);
        }
        write!(data, "\nendstream\nendobj\nstartxref\n{start}\n%%EOF").unwrap();
        data
    };
    let mut superseded = ALIAS.to_vec();
    let offset = superseded.len();
    writeln!(superseded, "2 0 obj\n<<>>\nendobj").unwrap();
    let start = superseded.len();
    write!(superseded, "xref\n2 1\n{offset:010} 00000 n \ntrailer\n<< /Root 1 0 R /Size 11 /Prev {prev} >>\nstartxref\n{start}\n%%EOF").unwrap();
    let mut reindexed = ALIAS.to_vec();
    let offset = ALIAS.windows(7).position(|w| w == b"2 0 obj").unwrap();
    let start = reindexed.len();
    write!(reindexed, "xref\n2 1\n{offset:010} 00001 n \ntrailer\n<< /Root 1 0 R /Size 11 /Prev {prev} >>\nstartxref\n{start}\n%%EOF").unwrap();
    assert_refused(vec![
        ("earlier-physical.pdf", update(2), "object_stream"),
        ("earlier-packed.pdf", update(9), "object_stream"),
        ("superseded.pdf", superseded, "object_stream"),
        ("reindexed.pdf", reindexed, "object_stream"),
    ]);
}
