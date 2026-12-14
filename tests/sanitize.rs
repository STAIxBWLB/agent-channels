use image::{DynamicImage, ImageFormat};
use lopdf::{Document, Object, Stream, dictionary};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Write},
    path::Path,
    process::Command,
};
use zip::{ZipWriter, write::SimpleFileOptions};

const MARK: &str = "PRIVATE_MARKER";

fn run(root: &Path, args: &[&str], ok: bool) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_achan"))
        .current_dir(root)
        .args(["sanitize", "--json"])
        .args(args)
        .output()
        .unwrap();
    for bytes in [&out.stderr, &out.stdout] {
        assert!(
            !String::from_utf8_lossy(bytes).contains(MARK),
            "metadata leaked"
        );
    }
    assert_eq!(out.status.success(), ok);
    if !ok {
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
        return Value::Null;
    }
    assert!(out.stderr.is_empty());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["contract"], "doc-sanitize-report-v1");
    value
}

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

fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    for (name, data) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn office(ext: &str, extra: &str) -> Vec<u8> {
    office_parts(ext, extra, MARK, &[])
}

fn office_parts(ext: &str, extra: &str, author: &str, parts: &[(&str, &[u8])]) -> Vec<u8> {
    let (part, tag, ty) = match ext {
        "docx" => ("word/document.xml", "document", "wordprocessingml.document"),
        "xlsx" => ("xl/workbook.xml", "workbook", "spreadsheetml.sheet"),
        _ => (
            "ppt/presentation.xml",
            "presentation",
            "presentationml.presentation",
        ),
    };
    let mut types = format!(
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/{part}" ContentType="application/vnd.openxmlformats-officedocument.{ty}.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#
    );
    let mut rel = format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{part}"/><Relationship Id="r2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#
    );
    // Accepted fixture parts need both OPC declarations and reachable edges.
    let mut main_rels = String::new();
    let prefix = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";
    let package = "http://schemas.openxmlformats.org/package/2006/relationships";
    for (index, (name, _)) in parts.iter().enumerate() {
        let (mime, edge) = match *name {
            "docProps/custom.xml" => ("custom-properties", "custom-properties"),
            "docProps/thumbnail.jpeg" => ("image/jpeg", "thumbnail"),
            "customXml/item1.xml" => ("application/xml", ""),
            "customXml/itemProps1.xml" => ("customXmlProperties", ""),
            "word/media/clean.jpg" => ("image/jpeg", ""),
            "word/media/image1.jpg" => ("image/jpeg", ""),
            "word/settings.xml" => ("wordprocessingml.settings", "settings"),
            "xl/worksheets/sheet1.xml" => ("spreadsheetml.worksheet", "worksheet"),
            _ => continue,
        };
        let mime = if mime.contains('/') {
            mime.to_owned()
        } else {
            format!("application/vnd.openxmlformats-officedocument.{mime}+xml")
        };
        types = types.replace(
            "</Types>",
            &format!(r#"<Override PartName="/{name}" ContentType="{mime}"/></Types>"#),
        );
        if edge.is_empty() {
            continue;
        }
        let ty = if edge == "thumbnail" {
            format!("{package}/metadata/thumbnail")
        } else {
            format!("{prefix}{edge}")
        };
        let item = format!(r#"<Relationship Id="extra{index}" Type="{ty}" Target="/{name}"/>"#);
        if name.starts_with("docProps/") {
            rel = rel.replace("</Relationships>", &format!("{item}</Relationships>"));
        } else {
            main_rels.push_str(&item);
        }
    }
    let edges = format!(r#"<Relationships xmlns="{package}">{main_rels}</Relationships>"#);
    let edge_path = match ext {
        "xlsx" => "xl/_rels/workbook.xml.rels",
        _ => "word/_rels/document.xml.rels",
    };
    let main = format!(
        r#"<w:{tag} xmlns:w="http://schemas.openxmlformats.org/{}/2006/main">{extra}</w:{tag}>"#,
        ty.split('.').next().unwrap()
    );
    let creator = if author.is_empty() {
        String::new()
    } else {
        format!("<dc:creator>{author}</dc:creator>")
    };
    let props = format!(
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">{creator}</cp:coreProperties>"#
    );
    let mut entries = vec![
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", rel.as_bytes()),
        (part, main.as_bytes()),
        ("docProps/core.xml", props.as_bytes()),
    ];
    if !main_rels.is_empty() {
        entries.push((edge_path, edges.as_bytes()));
    }
    entries.extend_from_slice(parts);
    archive(&entries)
}

fn raster(fmt: ImageFormat) -> Vec<u8> {
    let mut buf = Cursor::new(vec![]);
    DynamicImage::new_rgb8(4, 4)
        .write_to(&mut buf, fmt)
        .unwrap();
    let mut data = buf.into_inner();
    if fmt == ImageFormat::Jpeg {
        let mut segment = vec![255, 225, 0, (MARK.len() + 2) as u8];
        segment.extend(MARK.as_bytes());
        data.splice(2..2, segment);
    } else {
        let payload = format!("Author\0{MARK}");
        let mut block = (payload.len() as u32).to_be_bytes().to_vec();
        block.extend(b"tEXt");
        block.extend(payload.as_bytes());
        block.extend(crc32fast::hash(&block[4..]).to_be_bytes());
        data.splice(33..33, block);
    }
    data
}

fn examples() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    vec![
        ("a.pdf", pdf(dictionary! {}), "author"),
        ("a.docx", office("docx", ""), "author"),
        ("a.pptx", office("pptx", ""), "author"),
        ("a.xlsx", office("xlsx", ""), "author"),
        ("a.png", raster(ImageFormat::Png), "text"),
        ("a.jpg", raster(ImageFormat::Jpeg), "xmp"),
    ]
}

#[test]
fn inspection_reports_only_fixed_names_and_counts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, data, field) in examples() {
        fs::write(root.join(name), &data).unwrap();
        let r = run(root, &["inspect", name], true);
        assert_eq!(r["fields"][field], 1);
        assert_eq!(r["clean"], false);
        assert_eq!(r["refusals"], serde_json::json!([]));
        assert!(fs::read(root.join(name)).unwrap() == data);
    }
    fs::write(
        root.join("z.zip"),
        archive(&[
            ("PRIVATE_MARKER.pdf", &pdf(dictionary! {})),
            ("nested/a.png", &raster(ImageFormat::Png)),
        ]),
    )
    .unwrap();
    let r = run(root, &["inspect", "z.zip"], true);
    assert_eq!(r["members"], 2);
    assert_eq!(r["fields"]["author"], 1);
    assert_eq!(r["fields"]["text"], 1);
    assert_eq!(r["refusals"][0], "zip_container");
    assert_eq!(root.read_dir().unwrap().count(), 7);
}

#[test]
fn hwp_round_trip_with_installed_tool() {
    if Command::new("ahwp").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for ext in ["hwp", "hwpx"] {
        let name = format!("test.{ext}");
        assert!(
            Command::new("ahwp")
                .current_dir(dir.path())
                .args([
                    "new",
                    "-o",
                    &name,
                    "--set-meta",
                    "author=PRIVATE_MARKER",
                    "--set-meta",
                    "title=PRIVATE_MARKER@example.invalid"
                ])
                .output()
                .unwrap()
                .status
                .success()
        );
        let r = run(dir.path(), &["inspect", &name], true);
        assert_eq!(r["fields"]["author"], 1);
        assert_eq!(r["fields"]["title"], 1);
        round_trip(dir.path(), &name, "author");
    }
}

fn round_trip(root: &Path, name: &str, field: &str) -> Vec<u8> {
    let original = fs::read(root.join(name)).unwrap();
    let fingerprint = Sha256::digest(&original);
    let dest = format!("clean-{name}");
    let result = run(root, &["strip", name, "--output", &dest], true);
    assert_eq!(result["clean"], true);
    assert_eq!(result["removed"][field], 1);
    assert_eq!(result["fields"], serde_json::json!({}));
    let second = run(root, &["inspect", &dest], true);
    assert_eq!(second["clean"], true);
    assert_eq!(
        Sha256::digest(fs::read(root.join(name)).unwrap()),
        fingerprint
    );
    let copy = fs::read(root.join(dest)).unwrap();
    assert!(!copy.windows(MARK.len()).any(|w| w == MARK.as_bytes()));
    copy
}

#[test]
fn verified_copies_preserve_originals_and_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, data, field) in examples() {
        fs::write(root.join(name), &data).unwrap();
        let copy = round_trip(root, name, field);
        match name {
            "a.pdf" => {
                let doc = Document::load_mem(&copy).unwrap();
                assert_eq!(doc.get_pages().len(), 1);
                assert!(
                    doc.get_page_content(doc.get_pages()[&1])
                        .unwrap()
                        .starts_with(b"0 0 10 10 re f")
                );
                assert!(!doc.trailer.has(b"Info") && !doc.trailer.has(b"Prev"));
                assert_eq!(copy.windows(5).filter(|w| *w == b"%%EOF").count(), 1);
            }
            "a.png" | "a.jpg" => {
                assert!(
                    image::load_from_memory(&data).unwrap()
                        == image::load_from_memory(&copy).unwrap()
                );
            }
            _ => {
                use std::io::Read;
                let mut input = zip::ZipArchive::new(Cursor::new(data)).unwrap();
                let mut zip = zip::ZipArchive::new(Cursor::new(copy)).unwrap();
                assert_eq!(zip.len(), input.len());
                for i in 0..zip.len() {
                    let mut entry = zip.by_index(i).unwrap();
                    let mut content = vec![];
                    entry.read_to_end(&mut content).unwrap();
                    assert!(!content.windows(MARK.len()).any(|w| w == MARK.as_bytes()));
                    if !entry.name().starts_with("docProps/") {
                        let mut before = vec![];
                        input
                            .by_name(entry.name())
                            .unwrap()
                            .read_to_end(&mut before)
                            .unwrap();
                        assert!(before == content);
                    }
                }
            }
        }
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
fn review_history_signatures_encryption_and_containers_do_not_publish() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, bytes) in [
        ("comments.docx", office("docx", "<w:commentRangeStart/>")),
        (
            "link-comment.pdf",
            pdf(
                dictionary! {"Annots"=>vec![Object::Dictionary(dictionary!{"Subtype"=>"Link","Contents"=>Object::string_literal(MARK)})]},
            ),
        ),
        ("tracked.docx", office("docx", "<w:ins/>")),
        ("signed.xlsx", office("xlsx", "<Signature/>")),
        (
            "signed.pdf",
            pdf(dictionary! {"Perms"=>dictionary!{"DocMDP"=>dictionary!{"Type"=>"Sig"}}}),
        ),
        (
            "comments.pdf",
            pdf(dictionary! {"Annots"=>vec![Object::Dictionary(dictionary!{"Subtype"=>"Text"})]}),
        ),
        ("protected.pdf", encrypted()),
        ("container.zip", archive(&[("a.docx", &office("docx", ""))])),
        ("broken.docx", archive(&[("PRIVATE_MARKER", b"bad")])),
        ("broken.png", MARK.as_bytes().to_vec()),
    ] {
        let target = format!("copy-{name}");
        fs::write(root.join(name), &bytes).unwrap();
        run(root, &["strip", name, "-o", &target], false);
        assert!(!root.join(target).exists());
        assert!(fs::read(root.join(name)).unwrap() == bytes);
    }
}

#[test]
fn aliases_existing_files_and_escape_paths_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let original = pdf(dictionary! {});
    fs::write(root.join("a.pdf"), &original).unwrap();
    fs::hard_link(root.join("a.pdf"), root.join("hard.pdf")).unwrap();
    fs::write(root.join("other.pdf"), b"keep").unwrap();
    for dest in [
        "a.pdf",
        "./a.pdf",
        "hard.pdf",
        "other.pdf",
        "other.png",
        "../escape.pdf",
    ] {
        run(root, &["strip", "a.pdf", "-o", dest], false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("a.pdf", root.join("link.pdf")).unwrap();
        symlink(".", root.join("dir")).unwrap();
        run(root, &["strip", "a.pdf", "-o", "link.pdf"], false);
        run(root, &["strip", "link.pdf", "-o", "new.pdf"], false);
        run(root, &["strip", "a.pdf", "-o", "dir/new.pdf"], false);
        assert!(!root.join("new.pdf").exists());
    }
    assert!(fs::read(root.join("a.pdf")).unwrap() == original);
    assert_eq!(fs::read(root.join("other.pdf")).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn missing_tool_and_failed_final_hwp_check_never_publish() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.hwp"), b"synthetic").unwrap();
    let attempt = || {
        let out = Command::new(env!("CARGO_BIN_EXE_achan"))
            .current_dir(root)
            .env("PATH", root)
            .args(["sanitize", "strip", "a.hwp", "-o", "copy.hwp", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains(MARK));
        assert!(!root.join("copy.hwp").exists());
    };
    attempt();
    let tool = root.join("ahwp");
    // Simulate an adapter which loses verification support on the third call.
    fs::write(&tool,r#"#!/bin/sh
echo PRIVATE_MARKER >&2
dry=false
verified=true
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run) dry=true ;;
    --report) shift; report=$1 ;;
    -o) shift; output=$1 ;;
  esac
  shift
done
if [ -f emitted ]; then verified=false; echo checked > rechecked; fi
if [ "$dry" = false ]; then echo copy > "$output"; echo staged > emitted; fi
echo '{"contract":"hwp-redact-report-v1","schema_version":"1.0","total":0,"input_format":"hwp","output_format":"hwp","dry_run":'$dry',"protection":{"writable":true,"reasons":[],"unclassified":[]},"notes":["content_not_scanned"],"metadata":{"cleared":[],"masked":{},"refused_locations":{},"verified":'$verified'}}' > "$report"
"#).unwrap();
    fs::set_permissions(tool, fs::Permissions::from_mode(0o700)).unwrap();
    attempt();
    assert!(root.join("rechecked").exists());
    assert_eq!(fs::read(root.join("a.hwp")).unwrap(), b"synthetic");
}

#[test]
fn full_pdf_rewrite_drops_prior_revisions() {
    let original = pdf(dictionary! {});
    let old = Document::load_mem(&original).unwrap();
    let mut inc = lopdf::IncrementalDocument::create_from(original, old);
    let next = inc
        .new_document
        .add_object(dictionary! {"Author"=>Object::string_literal("LATEST_PRIVATE_MARKER")});
    inc.new_document.trailer.set("Info", next);
    let mut bytes = vec![];
    inc.save_to(&mut bytes).unwrap();
    assert_eq!(bytes.windows(5).filter(|w| *w == b"%%EOF").count(), 2);
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("revised.pdf"), bytes).unwrap();
    let copy = round_trip(dir.path(), "revised.pdf", "author");
    assert_eq!(copy.windows(5).filter(|w| *w == b"%%EOF").count(), 1);
}

#[test]
fn help_and_human_output_do_not_echo_values() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("PRIVATE_MARKER.pdf"), pdf(dictionary! {})).unwrap();
    for args in [["strip", "--help"], ["inspect", "PRIVATE_MARKER.pdf"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_achan"))
            .current_dir(dir.path())
            .arg("sanitize")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains(MARK));
        if args[0] == "strip" {
            assert!(
                text.contains("container_data")
                    && text.contains("desktop Office")
                    && text.contains("#17")
            );
        }
        assert!(text.contains(if args[0] == "strip" {
            "strip"
        } else {
            "author"
        }));
    }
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

fn jpeg(exif: bool) -> Vec<u8> {
    use image::{ImageEncoder, codecs::jpeg::JpegEncoder};
    let mut bytes = vec![];
    let mut encoder = JpegEncoder::new(&mut bytes);
    if exif {
        encoder.set_exif_metadata(MARK.as_bytes().to_vec()).unwrap();
    }
    encoder.encode_image(&DynamicImage::new_rgb8(4, 4)).unwrap();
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

fn assert_refused(cases: Vec<(&str, Vec<u8>, &str)>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, bytes, reason) in cases {
        let dest = format!("copy-{name}");
        fs::write(root.join(name), &bytes).unwrap();
        let report = run(root, &["inspect", name], true);
        assert_eq!(report["clean"], false, "{name}");
        assert!(
            report["refusals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == reason),
            "{name}"
        );
        run(root, &["strip", name, "-o", &dest], false);
        assert!(fs::read(root.join(name)).unwrap() == bytes);
        assert!(!root.join(dest).exists(), "{name}");
    }
}

#[test]
fn office_secondary_metadata_blocks_publication() {
    let docx = |name: &str, data: &[u8]| office_parts("docx", "", "", &[(name, data)]);
    let people = br#"<w15:people xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml">
        <w15:person w15:author="PRIVATE_MARKER"><w15:presenceInfo w15:userId="PRIVATE_MARKER"/></w15:person>
        </w15:people>"#;
    let path = r#"<x15ac:absPath xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"
        url="/PRIVATE_MARKER/"/>"#;
    let template = br#"<Relationships><Relationship
        Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate"
        TargetMode="External" Target="file:///PRIVATE_MARKER/template.dotx"/></Relationships>"#;
    let png = office_parts(
        "pptx",
        "",
        "",
        &[("ppt/media/picture.png", &raster(ImageFormat::Png))],
    );
    let custom = docx("customXml/item1.xml", b"<data>PRIVATE_MARKER</data>");
    let embedded = docx("word/embeddings/source.xlsx", &office("xlsx", ""));
    assert_refused(vec![
        ("people.docx", docx("word/people.xml", people), "people"),
        (
            "path.xlsx",
            office_parts("xlsx", path, "", &[]),
            "local_path",
        ),
        (
            "template.docx",
            docx("word/_rels/settings.xml.rels", template),
            "local_path",
        ),
        (
            "photo.docx",
            docx("word/media/photo.jpg", &jpeg(true)),
            "embedded_metadata",
        ),
        ("png.pptx", png, "embedded_metadata"),
        (
            "thumbnail.docx",
            docx("docProps/thumbnail.jpeg", &jpeg(true)),
            "embedded_metadata",
        ),
        ("custom.docx", custom, "unchecked"),
        ("embedded.docx", embedded, "unchecked"),
        (
            "invalid.docx",
            docx("word/media/photo.jpg", b"PRIVATE_MARKER"),
            "unchecked",
        ),
    ]);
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

#[test]
fn sanitize_strip_requires_a_source_argument() {
    let out = Command::new(env!("CARGO_BIN_EXE_achan"))
        .args(["sanitize", "strip"])
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let message = String::from_utf8(out.stderr).unwrap();
    assert!(message.contains("missing source file") && message.contains("strip <file>"));
}

#[test]
fn clean_embedded_media_and_ordinary_properties_remain_supported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="image" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/clean.jpg"/>
        <Relationship Id="link" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink"
        TargetMode="External" Target="https://example.invalid/"/></Relationships>"#;
    let props = br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties">
        <property name="PRIVATE_MARKER"/></Properties>"#;
    let word = office_parts(
        "docx",
        r#"<w:body><w:p><w:customXml w:element="item"/></w:p></w:body>"#,
        MARK,
        &[
            ("word/media/clean.jpg", &jpeg(false)),
            ("word/_rels/document.xml.rels", rels),
            ("docProps/custom.xml", props),
        ],
    );
    fs::write(root.join("ordinary.docx"), word).unwrap();
    round_trip(root, "ordinary.docx", "custom_property");
    fs::write(
        root.join("plain.pdf"),
        image_pdf(jpeg(false), "DCTDecode".into()),
    )
    .unwrap();
    let report = run(root, &["strip", "plain.pdf", "-o", "verified.pdf"], true);
    assert_eq!(report["clean"], true);
    assert_eq!(run(root, &["inspect", "verified.pdf"], true)["clean"], true);
}

fn bibliography(store: &str, props: &str) -> Vec<u8> {
    let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item1.xml"/></Relationships>"#;
    let link = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/></Relationships>"#;
    office_parts(
        "docx",
        "",
        "",
        &[
            ("word/_rels/document.xml.rels", rels),
            ("customXml/item1.xml", store.as_bytes()),
            ("customXml/itemProps1.xml", props.as_bytes()),
            ("customXml/_rels/item1.xml.rels", link),
        ],
    )
}

const SOURCES: &str = r#"<b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography" SelectedStyle="/APA.XSL" StyleName="APA" Version="6"></b:Sources>"#;
const STORE_PROPS: &str = r#"<ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{00000000-0000-4000-8000-000000000001}"><ds:schemaRefs><ds:schemaRef ds:uri="http://schemas.openxmlformats.org/officeDocument/2006/bibliography"/></ds:schemaRefs></ds:datastoreItem>"#;

#[test]
fn empty_word_bibliography_can_be_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("empty.docx"), bibliography(SOURCES, STORE_PROPS)).unwrap();
    assert_eq!(run(root, &["inspect", "empty.docx"], true)["clean"], true);
    let result = run(root, &["strip", "empty.docx", "-o", "copy.docx"], true);
    assert_eq!(result["clean"], true);
    assert_eq!(run(root, &["inspect", "copy.docx"], true)["clean"], true);
    let mut zip = zip::ZipArchive::new(fs::File::open(root.join("copy.docx")).unwrap()).unwrap();
    for (name, expected) in [
        ("customXml/item1.xml", SOURCES),
        ("customXml/itemProps1.xml", STORE_PROPS),
    ] {
        assert_eq!(
            std::io::read_to_string(zip.by_name(name).unwrap()).unwrap(),
            expected
        );
    }
}

#[test]
fn populated_or_unrecognized_bibliographies_are_unchecked() {
    let with = |content: &str| {
        bibliography(
            &SOURCES.replace("</b:Sources>", &format!("{content}</b:Sources>")),
            STORE_PROPS,
        )
    };
    assert_refused(vec![
        (
            "populated.docx",
            with("<b:Source><b:Author>PRIVATE_MARKER</b:Author></b:Source>"),
            "unchecked",
        ),
        ("text.docx", with("PRIVATE_MARKER"), "unchecked"),
        ("comment.docx", with("<!--PRIVATE_MARKER-->"), "unchecked"),
        ("pi.docx", with("<?x PRIVATE_MARKER?>"), "unchecked"),
        (
            "attribute.docx",
            bibliography(&SOURCES.replace("Version", "Author"), STORE_PROPS),
            "unchecked",
        ),
        (
            "namespace.docx",
            bibliography(
                &SOURCES.replace("/bibliography", "/PRIVATE_MARKER"),
                STORE_PROPS,
            ),
            "unchecked",
        ),
        (
            "itemprop.docx",
            bibliography(
                SOURCES,
                &STORE_PROPS.replace(
                    "<ds:schemaRefs>",
                    "<ds:Author>PRIVATE_MARKER</ds:Author><ds:schemaRefs>",
                ),
            ),
            "unchecked",
        ),
        (
            "reference.docx",
            bibliography(
                SOURCES,
                &STORE_PROPS.replace("/bibliography", "/PRIVATE_MARKER"),
            ),
            "unchecked",
        ),
    ]);
}

#[test]
fn powerpoint_modern_authors_are_people() {
    let authors =
        br#"<authorLst><author name="PRIVATE_MARKER" userId="PRIVATE_MARKER"/></authorLst>"#;
    let ppt = office_parts("pptx", "", "", &[("ppt/authors.xml", authors)]);
    assert_refused(vec![("authors.pptx", ppt, "people")]);
}

#[test]
fn pivot_cache_refresher_is_a_person() {
    let cache = br#"<pivotCacheDefinition xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" refreshedBy="PRIVATE_MARKER"/>"#;
    let book = office_parts(
        "xlsx",
        "",
        "",
        &[("xl/pivotCache/pivotCacheDefinition1.xml", cache)],
    );
    assert_refused(vec![("pivot.xlsx", book, "people")]);
}

#[test]
fn workbook_sharing_name_is_a_person() {
    let book = office_parts(
        "xlsx",
        r#"<w:fileSharing userName="PRIVATE_MARKER"/>"#,
        "",
        &[],
    );
    assert_refused(vec![("shared.xlsx", book, "people")]);
}

#[test]
fn unsupported_office_media_are_unchecked() {
    for ext in [
        "tiff", "webp", "gif", "heic", "svg", "emf", "wmf", "wav", "mp4",
    ] {
        let name = format!("ppt/media/sample.{ext}");
        let deck = office_parts("pptx", "", "", &[(&name, MARK.as_bytes())]);
        assert_refused(vec![("media.pptx", deck, "unchecked")]);
    }
}

#[test]
fn unsupported_pdf_jpx_is_unchecked() {
    assert_refused(vec![(
        "image.pdf",
        image_pdf(MARK.as_bytes().to_vec(), "JPXDecode".into()),
        "unchecked",
    )]);
}

#[test]
fn thumbnail_uses_the_same_raster_policy() {
    let deck = |bytes: &[u8]| office_parts("pptx", "", "", &[("docProps/thumbnail.jpeg", bytes)]);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("deck.pptx"), deck(&jpeg(false))).unwrap();
    assert_eq!(run(root, &["inspect", "deck.pptx"], true)["clean"], true);
    assert_eq!(
        run(root, &["strip", "deck.pptx", "-o", "copy.pptx"], true)["clean"],
        true
    );
    assert_refused(vec![
        ("dirty.pptx", deck(&jpeg(true)), "embedded_metadata"),
        (
            "unknown.pptx",
            office_parts(
                "pptx",
                "",
                "",
                &[("docProps/thumbnail.wmf", MARK.as_bytes())],
            ),
            "unchecked",
        ),
    ]);
}

#[test]
fn word_revision_markup_blocks_publication() {
    let tracked = r#"<w:body><w:p>
        <w:customXmlInsRangeStart w:id="1" w:author="PRIVATE_MARKER"/>
        <w:customXml w:element="item"><w:r><w:t>sample</w:t></w:r></w:customXml>
        <w:customXmlInsRangeEnd w:id="1"/>
    </w:p></w:body>"#;
    let doc = |markup: &str| office_parts("docx", markup, "", &[]);
    let merge = r#"<w:cellMerge w:author="PRIVATE_MARKER"/>"#;
    let alias = r#"<w:other xmlns:a="http://schemas.openxmlformats.org/wordprocessingml/2006/main" a:author="PRIVATE_MARKER"/>"#;
    let strict = r#"<w:other xmlns:a="http://purl.oclc.org/ooxml/wordprocessingml/main" a:author="PRIVATE_MARKER"/>"#;
    assert_refused(vec![
        ("range.docx", doc(tracked), "tracked_changes"),
        ("merge.docx", doc(merge), "tracked_changes"),
        ("author.docx", doc(alias), "tracked_changes"),
        ("strict.docx", doc(strict), "tracked_changes"),
    ]);
    // Check each boundary alone too. A missing partner must not hide a revision.
    for tag in [
        "customXmlInsRangeStart",
        "customXmlInsRangeEnd",
        "customXmlDelRangeStart",
        "customXmlDelRangeEnd",
        "customXmlMoveFromRangeStart",
        "customXmlMoveFromRangeEnd",
        "customXmlMoveToRangeStart",
        "customXmlMoveToRangeEnd",
        "customXmlConflictInsRangeStart",
        "customXmlConflictInsRangeEnd",
        "customXmlConflictDelRangeStart",
        "customXmlConflictDelRangeEnd",
        "conflictIns",
        "conflictDel",
        "cellMerge",
        "delInstrText",
    ] {
        let namespace = if tag.starts_with("conflict") || tag.starts_with("customXmlConflict") {
            "http://schemas.microsoft.com/office/word/2010/wordml"
        } else {
            "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        };
        let markup =
            format!(r#"<w:body><w:p><r:{tag} xmlns:r="{namespace}" w:id="1"/></w:p></w:body>"#);
        let file = format!("{tag}.docx");
        assert_refused(vec![(&file, doc(&markup), "tracked_changes")]);
    }
}

#[test]
fn word_write_protection_in_settings_blocks_publication() {
    let settings = br#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:writeProtection w:recommended="1"/></w:settings>"#;
    let doc = office_parts("docx", "", "", &[("word/settings.xml", settings)]);
    assert_refused(vec![("protected.docx", doc, "protected")]);
}

#[test]
fn office_identity_protection_and_hidden_parts_are_refused() {
    let word_settings = |settings: &str| {
        let xml = format!(
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{settings}</w:settings>"#
        );
        office_parts("docx", "", "", &[("word/settings.xml", xml.as_bytes())])
    };
    let permission = office_parts(
        "docx",
        r#"<w:permStart w:ed="PRIVATE_MARKER" w:id="1"/>"#,
        "",
        &[],
    );
    let view = office_parts(
        "xlsx",
        r#"<w:customWorkbookView name="PRIVATE_MARKER"/>"#,
        "",
        &[],
    );
    let connections = office_parts(
        "xlsx",
        "",
        "",
        &[(
            "xl/connections.xml",
            br#"<connections><connection name="PRIVATE_MARKER"/></connections>"#,
        )],
    );
    let tags = office_parts(
        "pptx",
        "",
        "",
        &[(
            "ppt/tags/tag1.xml",
            br#"<tagLst><tag val="PRIVATE_MARKER"/></tagLst>"#,
        )],
    );
    assert_refused(vec![
        (
            "modify.pptx",
            office_parts("pptx", "<w:modifyVerifier/>", "", &[]),
            "protected",
        ),
        ("permission.docx", permission, "people"),
        ("view.xlsx", view, "people"),
        ("connections.xlsx", connections, "unchecked"),
        (
            "merge.docx",
            word_settings(
                r#"<w:mailMerge><w:connectString w:val="PRIVATE_MARKER"/></w:mailMerge>"#,
            ),
            "unchecked",
        ),
        (
            "vars.docx",
            word_settings(r#"<w:docVars><w:docVar w:name="PRIVATE_MARKER"/></w:docVars>"#),
            "unchecked",
        ),
        ("tags.pptx", tags, "unchecked"),
    ]);
}

#[test]
fn ordinary_office_layout_and_sheet_protection_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let doc = office(
        "docx",
        r#"<w:body><w:tbl><w:tr><w:tc><w:tcPr><w:vMerge/><w:gridSpan w:val="2"/></w:tcPr></w:tc></w:tr></w:tbl></w:body>"#,
    );
    let sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetProtection sheet="1"/></worksheet>"#;
    let book = office_parts("xlsx", "", MARK, &[("xl/worksheets/sheet1.xml", sheet)]);
    for (name, bytes) in [
        ("table.docx", doc),
        ("sheet.xlsx", book),
        ("deck.pptx", office("pptx", "<w:sldIdLst/>")),
    ] {
        fs::write(dir.path().join(name), bytes).unwrap();
        let copy = round_trip(dir.path(), name, "author");
        let part = match name {
            "sheet.xlsx" => "xl/worksheets/sheet1.xml",
            "table.docx" => "word/document.xml",
            _ => "ppt/presentation.xml",
        };
        let payload = |data| {
            let mut zip = zip::ZipArchive::new(Cursor::new(data)).unwrap();
            std::io::read_to_string(zip.by_name(part).unwrap()).unwrap()
        };
        assert_eq!(
            payload(copy),
            payload(fs::read(dir.path().join(name)).unwrap())
        );
    }
}

#[path = "sanitize/coverage.rs"]
mod coverage;
