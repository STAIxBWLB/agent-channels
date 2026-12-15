use image::{DynamicImage, ImageFormat};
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
            ("PRIVATE_MARKER.docx", &office("docx", "")),
            ("nested/a.png", &raster(ImageFormat::Png)),
        ]),
    )
    .unwrap();
    let r = run(root, &["inspect", "z.zip"], true);
    assert_eq!(r["members"], 2);
    assert_eq!(r["fields"]["author"], 1);
    assert_eq!(r["fields"]["text"], 1);
    assert_eq!(r["refusals"][0], "zip_container");
    assert_eq!(root.read_dir().unwrap().count(), 6);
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

#[test]
fn pdf_input_is_refused_before_parsing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let input = "PRIVATE_MARKER.PDF";
    let data = b"%PDF-1.4\n% PRIVATE_MARKER\n%%EOF\n";
    fs::write(root.join(input), data).unwrap();
    for args in [&["inspect", input][..], &["strip", input, "-o", "copy.pdf"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_achan"))
            .current_dir(root)
            .args(["sanitize", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        let reason = String::from_utf8(out.stderr).unwrap();
        assert!(reason.contains("unsupported format") && !reason.contains(MARK));
        assert!(!root.join("copy.pdf").exists());
        assert_eq!(fs::read(root.join(input)).unwrap(), data);
    }
    assert_refused(vec![(
        "nested.zip",
        archive(&[("file.pdf", data)]),
        "unverified_member",
    )]);
}

#[test]
fn review_history_signatures_encryption_and_containers_do_not_publish() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Mark the first member of an otherwise supported package as encrypted.
    let mut encrypted = office("docx", "");
    let central = zip::ZipArchive::new(Cursor::new(&encrypted))
        .unwrap()
        .central_directory_start() as usize;
    encrypted[6] |= 1;
    encrypted[central + 8] |= 1;
    for (name, bytes) in [
        ("encrypted.docx", encrypted),
        ("comments.docx", office("docx", "<w:commentRangeStart/>")),
        ("tracked.docx", office("docx", "<w:ins/>")),
        ("signed.xlsx", office("xlsx", "<Signature/>")),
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
    let original = office("docx", "");
    fs::write(root.join("a.docx"), &original).unwrap();
    fs::hard_link(root.join("a.docx"), root.join("hard.docx")).unwrap();
    fs::write(root.join("other.docx"), b"keep").unwrap();
    for dest in [
        "a.docx",
        "./a.docx",
        "hard.docx",
        "other.docx",
        "other.png",
        "../escape.docx",
    ] {
        run(root, &["strip", "a.docx", "-o", dest], false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("a.docx", root.join("link.docx")).unwrap();
        symlink(".", root.join("dir")).unwrap();
        run(root, &["strip", "a.docx", "-o", "link.docx"], false);
        run(root, &["strip", "link.docx", "-o", "new.docx"], false);
        run(root, &["strip", "a.docx", "-o", "dir/new.docx"], false);
        assert!(!root.join("new.docx").exists());
    }
    assert!(fs::read(root.join("a.docx")).unwrap() == original);
    assert_eq!(fs::read(root.join("other.docx")).unwrap(), b"keep");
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
fn help_and_human_output_do_not_echo_values() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("PRIVATE_MARKER.docx"), office("docx", "")).unwrap();
    for args in [["strip", "--help"], ["inspect", "PRIVATE_MARKER.docx"]] {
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
                    && text.contains("PDF input is refused")
                    && text.contains("directories and links stable")
            );
        }
        assert!(text.contains(if args[0] == "strip" {
            "strip"
        } else {
            "author"
        }));
    }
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
