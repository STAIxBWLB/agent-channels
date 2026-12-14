use image::{DynamicImage, ImageFormat};
use lopdf::{Document, Object, Stream, dictionary};
use serde_json::Value;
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
    let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()]});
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
    let (part, tag, ty) = match ext {
        "docx" => ("word/document.xml", "document", "wordprocessingml.document"),
        "xlsx" => ("xl/workbook.xml", "workbook", "spreadsheetml.sheet"),
        _ => (
            "ppt/presentation.xml",
            "presentation",
            "presentationml.presentation",
        ),
    };
    let types = format!(
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/{part}" ContentType="application/vnd.openxmlformats-officedocument.{ty}.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#
    );
    let rel = format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="{part}"/><Relationship Id="r2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#
    );
    let main = format!(
        r#"<w:{tag} xmlns:w="http://schemas.openxmlformats.org/{}/2006/main">{extra}</w:{tag}>"#,
        ty.split('.').next().unwrap()
    );
    let props = format!(
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>{MARK}</dc:creator></cp:coreProperties>"#
    );
    archive(&[
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", rel.as_bytes()),
        (part, main.as_bytes()),
        ("docProps/core.xml", props.as_bytes()),
    ])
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
fn inspect_hwp_with_installed_tool() {
    if Command::new("ahwp").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for ext in ["hwp", "hwpx"] {
        let name = format!("test.{ext}");
        assert!(
            Command::new("ahwp")
                .current_dir(dir.path())
                .args(["new", "-o", &name, "--set-meta", "author=PRIVATE_MARKER"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let r = run(dir.path(), &["inspect", &name], true);
        assert_eq!(r["fields"]["author"], 1);
    }
}
