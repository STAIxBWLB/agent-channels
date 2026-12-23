//! Extend the synthetic packages built by tests/fixtures/sanitize/make.py.
//! The additions model desktop structures independently of the sanitizer tables.
use achan_sanitize::{Error, inspect, strip};
use roxmltree::Document;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

type Parts = BTreeMap<String, Vec<u8>>;
const TYPES: &str = "[Content_Types].xml";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const GUID: &str = "{76543210-1234-4321-9234-000000000017}";
const THEME: &str = "ppt/theme/theme1.xml";
const GLOSSARY: &str = "word/glossary/document.xml";
const INPUTS: [&str; 3] = ["default.docx", "openpyxl.xlsx", "default.pptx"];

fn unpack(bytes: &[u8]) -> Parts {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut files = Parts::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        assert!(files.insert(entry.name().into(), data).is_none());
    }
    files
}

fn pack(parts: &Parts) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in parts {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn replace(parts: &mut Parts, part: &str, old: &str, new: &str) {
    let bytes = parts.get_mut(part).unwrap();
    let xml = std::str::from_utf8(bytes).unwrap();
    assert!(xml.contains(old), "{part}: {old}");
    *bytes = xml.replacen(old, new, 1).into_bytes();
}

fn desktop(name: &str) -> Parts {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sanitize");
    let mut f = unpack(&fs::read(base.join(name)).unwrap());
    match name {
        "default.docx" => {
            replace(
                &mut f,
                "word/settings.xml",
                "</w:settings>",
                &format!(
                    r#"<w15:docId xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" w15:val="{GUID}"/></w:settings>"#
                ),
            );
            replace(
                &mut f,
                TYPES,
                "</Types>",
                r#"<Override PartName="/word/glossary/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.glossary+xml"/><Override PartName="/word/glossary/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/></Types>"#,
            );
            replace(
                &mut f,
                "word/_rels/document.xml.rels",
                "</Relationships>",
                &format!(
                    r#"<Relationship Id="rId11" Type="{REL}/glossaryDocument" Target="glossary/document.xml"/></Relationships>"#
                ),
            );
            f.insert("word/glossary/document.xml".into(), format!(
r#"<w:glossaryDocument xmlns:w="{WORD}"><w:docParts><w:docPart><w:docPartPr><w:name w:val="Sample"/><w:guid w:val="{GUID}"/></w:docPartPr><w:docPartBody><w:p><w:r><w:t>Glossary content</w:t></w:r></w:p></w:docPartBody></w:docPart></w:docParts></w:glossaryDocument>"#).into_bytes());
            replace(
                &mut f,
                "word/document.xml",
                "<w:body>",
                r#"<w:body><w:sdt><w:sdtPr><w:alias w:val="Meeting"/><w:tag w:val="agenda"/><w:placeholder><w:docPart w:val="Sample"/></w:placeholder></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Visible agenda</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            );
            replace(
                &mut f,
                "word/webSettings.xml",
                "<w:allowPNG/>",
                "<w:relyOnVML/><w:allowPNG/>",
            );
            f.insert("word/glossary/_rels/document.xml.rels".into(), format!(
r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL}/settings" Target="settings.xml"/></Relationships>"#).into_bytes());
            f.insert("word/glossary/settings.xml".into(), format!(
r#"<w:settings xmlns:w="{WORD}"><w:zoom w:val="bestFit" w:percent="100"/></w:settings>"#).into_bytes());
        }
        "openpyxl.xlsx" => {
            replace(
                &mut f,
                TYPES,
                "</Types>",
                r#"<Override PartName="/xl/printerSettings/printerSettings1.bin" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.printerSettings"/></Types>"#,
            );
            f.insert(
                "xl/printerSettings/printerSettings1.bin".into(),
                b"PRIVATE_PRINTER".to_vec(),
            );
            replace(
                &mut f,
                "xl/worksheets/_rels/sheet1.xml.rels",
                "</Relationships>",
                &format!(
                    r#"<Relationship Id="rIdPrinter" Type="{REL}/printerSettings" Target="../printerSettings/printerSettings1.bin"/></Relationships>"#
                ),
            );
            replace(
                &mut f,
                "xl/worksheets/sheet1.xml",
                "<drawing ",
                &format!(
                    r#"<pageSetup xmlns:r="{REL}" orientation="landscape" paperSize="9" r:id="rIdPrinter" scale="50"/><drawing "#
                ),
            );
            replace(
                &mut f,
                "xl/worksheets/sheet1.xml",
                "<worksheet ",
                &format!(
                    r#"<worksheet xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xr:uid="{GUID}" "#
                ),
            );
            replace(
                &mut f,
                "xl/workbook.xml",
                "<bookViews>",
                &format!(
                    r#"<mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" Requires="x15"><x15ac:absPath xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac" url="file:///PRIVATE_FOLDER/"/></mc:Choice></mc:AlternateContent><xr:revisionPtr xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" revIDLastSave="1" documentId="{GUID}"/><bookViews>"#
                ),
            );
            replace(
                &mut f,
                "xl/charts/chart1.xml",
                "</ser>",
                &format!(
                    r#"<extLst><ext uri="{{C3380CC4-5D6E-409C-BE32-E72D297353CC}}"><c16:uniqueId xmlns:c16="http://schemas.microsoft.com/office/drawing/2014/chart" val="{GUID}"/></ext></extLst></ser>"#
                ),
            );
        }
        "default.pptx" => {
            replace(
                &mut f,
                THEME,
                "<a:latin ",
                r#"<a:latin panose="020F0502020204030204" "#,
            );
            replace(
                &mut f,
                THEME,
                "</a:theme>",
                &format!(
                    r#"<a:extLst><a:ext uri="{{05A4C25C-085E-4340-85A3-A5531E510DB2}}"><thm15:themeFamily xmlns:thm15="http://schemas.microsoft.com/office/thememl/2012/main" name="Sample" id="{GUID}" vid="{{12345678-1234-4321-9234-000000000017}}"/></a:ext></a:extLst></a:theme>"#
                ),
            );
            replace(
                &mut f,
                "ppt/slides/slide1.xml",
                "</p:cSld>",
                r#"<p:extLst><p:ext uri="{BB962C8B-B14F-4D97-AF65-F5344CB8AC3E}"><p14:creationId xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" val="117771177"/></p:ext></p:extLst></p:cSld>"#,
            );
        }
        _ => unreachable!(),
    }
    f
}

// The only permitted edits to the injected body XML are the exact metadata
// ranges. Retain the extension lists and every unrelated byte.
fn check_body(name: &str, input: &Parts, copy: &Parts) {
    let except = |part: &str, begin: &str, end: &str| {
        let mut expected = String::from_utf8(input[part].clone()).unwrap();
        let start = expected.find(begin).unwrap();
        let stop = start + expected[start..].find(end).unwrap() + end.len();
        expected.replace_range(start..stop, "");
        assert!(copy[part] == expected.as_bytes(), "{part}");
    };
    match name {
        "default.docx" => except(GLOSSARY, "<w:guid ", "/>"),
        "default.pptx" => {
            except("ppt/slides/slide1.xml", "<p:ext uri=", "</p:ext>");
            except(THEME, "<a:ext uri=", "</a:ext>");
        }
        "openpyxl.xlsx" => {
            except("xl/charts/chart1.xml", "<ext uri=", "</ext>");
            let sheet = "xl/worksheets/sheet1.xml";
            let expected = std::str::from_utf8(&input[sheet])
                .unwrap()
                .replace(&format!(r#"xr:uid="{GUID}""#), "")
                .replace(r#"r:id="rIdPrinter""#, "");
            assert!(copy[sheet] == expected.as_bytes(), "{sheet}");
        }
        _ => unreachable!(),
    }
}

fn check_relationships(parts: &Parts) {
    for (name, data) in parts {
        if !name.ends_with(".rels") {
            continue;
        }
        let base = name.rsplit_once("_rels/").unwrap().0;
        let doc = Document::parse(std::str::from_utf8(data).unwrap()).unwrap();
        for link in doc.root_element().children().filter(|n| n.is_element()) {
            let target = link.attribute("Target").unwrap();
            let mut resolved = if target.starts_with('/') {
                Vec::new()
            } else {
                base.split('/').filter(|c| !c.is_empty()).collect()
            };
            for item in target.split('/') {
                match item {
                    "" | "." => (),
                    ".." => {
                        resolved.pop().unwrap();
                    }
                    _ => resolved.push(item),
                }
            }
            assert!(parts.contains_key(&resolved.join("/")), "{name}: {target}");
        }
    }
}

fn round_trip(name: &str) -> Vec<u8> {
    verify_copy(name, &desktop(name))
}

fn verify_copy(name: &str, input: &Parts) -> Vec<u8> {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let raw = pack(input);
    fs::write(root.join(name), &raw).unwrap();
    let dest = Path::new("clean").with_extension(Path::new(name).extension().unwrap());
    let before = json!(inspect(root, Path::new(name)).unwrap());
    assert_eq!(before["refusals"], json!([]), "{name}: {before}");
    let report = json!(strip(root, Path::new(name), &dest).unwrap());
    assert_eq!(report["removed"], before["fields"]);
    assert_eq!(fs::read(root.join(name)).unwrap(), raw);
    assert!(inspect(root, &dest).unwrap().clean);
    let bytes = fs::read(root.join(dest)).unwrap();
    let clean = unpack(&bytes);
    check_relationships(&clean);
    check_body(name, input, &clean);
    let (fields, body): (&[&str], &[&str]) = match name {
        "default.docx" => (
            &["thumbnail", "document_id", "glossary_id"],
            &[
                "word/document.xml",
                "word/webSettings.xml",
                "word/glossary/settings.xml",
            ],
        ),
        "openpyxl.xlsx" => (
            &[
                "printer_settings",
                "saved_folder_path",
                "revision_pointer",
                "sheet_uid",
                "chart_tracking_id",
            ],
            &["xl/drawings/drawing1.xml"],
        ),
        "default.pptx" => (
            &[
                "thumbnail",
                "printer_settings",
                "creation_id",
                "theme_family_id",
            ],
            &["ppt/notesSlides/notesSlide1.xml"],
        ),
        _ => unreachable!(),
    };
    for field in fields {
        assert!(
            report["removed"][field].as_u64().unwrap_or(0) > 0,
            "{name}: {field}: {report}"
        );
    }
    for path in body {
        assert!(input[*path] == clean[*path], "{path}");
    }
    for (path, data) in &clean {
        let text = String::from_utf8_lossy(data);
        for marker in [
            GUID,
            "PRIVATE_FOLDER",
            "PRIVATE_PRINTER",
            "rIdPrinter",
            "printerSettings",
            "thumbnail",
            "117771177",
        ] {
            assert!(
                !text.contains(marker) && !path.contains(marker),
                "{path}: {marker}"
            );
        }
    }
    bytes
}

#[test]
fn desktop_word() {
    round_trip("default.docx");
}

#[test]
fn desktop_emf_preview() {
    let name = "default.docx";
    let mut parts = desktop(name);
    parts.remove("docProps/thumbnail.jpeg").unwrap();
    parts.insert("docProps/thumbnail.emf".into(), b"PRIVATE_PREVIEW".to_vec());
    replace(&mut parts, "_rels/.rels", "thumbnail.jpeg", "thumbnail.emf");
    replace(
        &mut parts,
        TYPES,
        r#"Extension="jpeg" ContentType="image/jpeg""#,
        r#"Extension="emf" ContentType="image/x-emf""#,
    );
    let cleaned = unpack(&verify_copy(name, &parts));
    assert!(!String::from_utf8_lossy(&cleaned[TYPES]).contains("image/x-emf"));
}

#[test]
fn desktop_excel() {
    round_trip("openpyxl.xlsx");
}

#[test]
fn desktop_powerpoint() {
    round_trip("default.pptx");
}

#[test]
#[ignore = "writes the three synthetic copies for manual Office verification"]
fn desktop_copies() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/desktop-check");
    fs::create_dir_all(&target).unwrap();
    for name in INPUTS {
        let dest = target
            .join("sample")
            .with_extension(Path::new(name).extension().unwrap());
        let bytes = round_trip(name);
        fs::File::create_new(dest)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
    }
}

#[test]
fn desktop_grouped_drawing_and_vml_fallback() {
    let name = "default.docx";
    let member = "word/document.xml";
    let mut parts = desktop(name);
    replace(
        &mut parts,
        member,
        "<w:body>",
        r##"<w:body><w:p><w:r><mc:AlternateContent>
<mc:Choice Requires="wpg"><w:drawing><wp:inline>
<wp:extent cx="914400" cy="457200"/><wp:docPr id="17" name="Sample"/>
<a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
<a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup">
<wpg:wgp><wpg:cNvGrpSpPr/><wpg:grpSpPr><a:xfrm>
<a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/>
<a:chOff x="0" y="0"/><a:chExt cx="914400" cy="457200"/>
</a:xfrm></wpg:grpSpPr><wps:wsp><wps:cNvSpPr/><wps:spPr>
<a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></a:xfrm>
<a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="225588"/></a:solidFill>
</wps:spPr><wps:bodyPr/></wps:wsp></wpg:wgp>
</a:graphicData></a:graphic></wp:inline></w:drawing></mc:Choice>
<mc:Fallback><w:pict><v:rect style="width:72pt;height:36pt" fillcolor="#225588"></v:rect></w:pict></mc:Fallback>
</mc:AlternateContent></w:r></w:p>"##,
    );
    verify_copy(name, &parts);
    for (before, after) in [
        ("<v:rect ", r#"<v:rect o:gfxdata="UEsDBA==" "#),
        (
            "</v:rect>",
            r#"<v:fill src="file:///PRIVATE_FOLDER/paint.png"/></v:rect>"#,
        ),
    ] {
        let mut bad = parts.clone();
        replace(&mut bad, member, before, after);
        refused(name, member, &bad);
    }
}

fn refused(name: &str, member: &str, parts: &Parts) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join(name), pack(parts)).unwrap();
    let input = Path::new(name);
    let output = Path::new("refused").with_extension(input.extension().unwrap());
    let report = json!(inspect(root, input).unwrap());
    assert!(
        !report["refusals"].as_array().unwrap().is_empty(),
        "{member}: {report}"
    );
    assert!(!report.to_string().contains("PRIVATE_"));
    assert_eq!(strip(root, input, &output).unwrap_err(), Error::Refused);
    assert!(!root.join(output).exists());
}

#[test]
fn desktop_sensitive_insertions_never_publish_a_copy() {
    for (name, member, close, insertion) in [
        (
            "default.pptx",
            "ppt/slides/slide1.xml",
            "</p:ext>",
            "PRIVATE_TEXT",
        ),
        (
            "default.docx",
            "word/document.xml",
            "</w:sdtPr>",
            r#"<w:dataBinding w:xpath="/PRIVATE_RECORD" w:storeItemID="{76543210-1234-4321-9234-000000000017}"/>"#,
        ),
        (
            "default.pptx",
            THEME,
            "</a:ext>",
            r#"<a:unknown val="PRIVATE_ID"/>"#,
        ),
        (
            "default.docx",
            "word/glossary/document.xml",
            "</w:p>",
            r#"<w:hyperlink xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="missing"/>"#,
        ),
        (
            "default.docx",
            "word/glossary/document.xml",
            "</w:p>",
            r#"<w:r w:unknown="PRIVATE_PERSON"/>"#,
        ),
        (
            "openpyxl.xlsx",
            "xl/workbook.xml",
            "</workbook>",
            r#"<x15ac:absPath xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac" url="file:///PRIVATE_FOLDER/"/>"#,
        ),
        (
            "openpyxl.xlsx",
            "xl/workbook.xml",
            "</workbook>",
            r#"<x15:workbookPr xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" chartTrackingRefBase="PRIVATE_ID"/>"#,
        ),
        (
            "default.docx",
            "word/glossary/document.xml",
            "</w:p>",
            r#"<w:ins w:author="PRIVATE_PERSON" w:id="7"/>"#,
        ),
        (
            "default.docx",
            "word/glossary/settings.xml",
            "</w:settings>",
            r#"<w:mailMerge><w:dataSource xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rIdHidden"/></w:mailMerge>"#,
        ),
        (
            "default.docx",
            "word/settings.xml",
            "</w:settings>",
            r#"<w15:person xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" w15:author="PRIVATE_PERSON"/>"#,
        ),
        (
            "openpyxl.xlsx",
            "xl/workbook.xml",
            "</mc:AlternateContent>",
            r#"<mc:Fallback><fileSharing userName="PRIVATE_PERSON"/></mc:Fallback>"#,
        ),
        (
            "openpyxl.xlsx",
            "xl/workbook.xml",
            "</workbook>",
            r#"<externalReferences><externalReference xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rIdHidden"/></externalReferences>"#,
        ),
        (
            "openpyxl.xlsx",
            "xl/charts/chart1.xml",
            "</ext>",
            r#"<c16:unknown xmlns:c16="http://schemas.microsoft.com/office/drawing/2014/chart" val="PRIVATE_ID"/>"#,
        ),
        (
            "default.pptx",
            "ppt/slides/slide1.xml",
            "</p:cSld>",
            r#"<p:cm authorId="4" idx="1"/>"#,
        ),
    ] {
        let mut parts = desktop(name);
        replace(&mut parts, member, close, &format!("{insertion}{close}"));
        refused(name, member, &parts);
    }
}
