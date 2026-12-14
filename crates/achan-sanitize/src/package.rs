use super::{Error, Report, Result};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    path::Path,
};
use zip::ZipArchive;

type Files = BTreeMap<String, Vec<u8>>;

// One expansion budget for all members and descendants. No member is extracted.
fn unpack(data: &[u8], budget: &mut u64, report: &mut Report) -> Result<Files> {
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|_| Error::Invalid)?;
    if zip.len() > 2048 {
        return Err(Error::Limit);
    }
    if !zip.comment().is_empty() {
        report.refuse("comments")
    }
    let mut files = Files::new();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let file = zip.by_index(i).map_err(|_| Error::Invalid)?;
        let name = file.name().to_owned();
        if file.enclosed_name().is_none()
            || file.is_symlink()
            || file.encrypted()
            || name.contains(['\\', ':'])
            || name.split('/').any(|p| matches!(p, ".." | "."))
            || !seen.insert(name.to_ascii_lowercase())
        {
            return Err(Error::Invalid);
        }
        if file.is_dir() {
            continue;
        }
        if !file.comment().is_empty() {
            report.refuse("comments")
        }
        if file.size() > *budget {
            return Err(Error::Limit);
        }
        let mut bytes = vec![];
        file.take(*budget + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Invalid)?;
        *budget = budget.checked_sub(bytes.len() as u64).ok_or(Error::Limit)?;
        files.insert(name, bytes);
    }
    Ok(files)
}

fn xml(data: &[u8]) -> Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse(std::str::from_utf8(data).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)
}

fn properties(name: &str) -> bool {
    matches!(
        name,
        "docProps/core.xml" | "docProps/app.xml" | "docProps/custom.xml"
    )
}

// Word may save an empty bibliography even when the document has no sources.
// Validate every part independently. A recognized relationship cannot exempt
// another item in the same package.
fn empty_bibliography(name: &str, data: &[u8], files: &Files) -> bool {
    const BIB: &str = "http://schemas.openxmlformats.org/officeDocument/2006/bibliography";
    const DS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/customXml";
    const REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    let Ok(doc) = xml(data) else { return false };
    if doc.root().children().count() != 1 {
        return false;
    }
    let root = doc.root_element();
    // Accept only the matching numbered Word part names below.
    let Some(index) = name
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
    else {
        return false;
    };
    let item = format!("customXml/item{index}.xml");
    if name == item {
        return root.has_tag_name((BIB, "Sources"))
            && !root.has_children()
            && root.attributes().all(|a| {
                a.namespace().is_none()
                    && matches!(a.name(), "SelectedStyle" | "StyleName" | "Version")
            });
    }
    if !files.contains_key(&item) {
        return false;
    }
    let props = format!("itemProps{index}.xml");
    if name == format!("customXml/{props}") {
        return root.has_tag_name((DS, "datastoreItem"))
            && root.attributes().len() == 1
            && root
                .attribute((DS, "itemID"))
                .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
            && root.children().all(|refs| {
                refs.has_tag_name((DS, "schemaRefs"))
                    && refs.attributes().len() == 0
                    && refs.children().all(|r| {
                        r.has_tag_name((DS, "schemaRef"))
                            && !r.has_children()
                            && r.attributes().len() == 1
                            && r.attribute((DS, "uri")) == Some(BIB)
                    })
            });
    }
    const PROPS_REL: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps";
    name == format!("customXml/_rels/item{index}.xml.rels")
        && files.contains_key(&format!("customXml/{props}"))
        && root.has_tag_name((REL, "Relationships"))
        && root.attributes().len() == 0
        && root.children().all(|r| {
            r.has_tag_name((REL, "Relationship"))
                && !r.has_children()
                && r.attributes().len() == 3
                && r.attribute("Id").is_some()
                && r.attribute("Type") == Some(PROPS_REL)
                && r.attribute("Target") == Some(props.as_str())
        })
}

fn check_part(name: &str, data: &[u8], report: &mut Report) {
    if matches!(name, "word/people.xml" | "ppt/authors.xml") {
        report.refuse("people")
    }
    if name == "xl/connections.xml" || name.starts_with("ppt/tags/") {
        report.refuse("unchecked")
    }
    // Nested packages and compound documents can also have generic .bin names.
    const ZIP: &[u8] = &[80, 75, 3, 4];
    const CFB: &[u8] = &[208, 207, 17, 224, 161, 177, 26, 225];
    if name.split('/').any(|s| s == "embeddings")
        || matches!(
            name.rsplit('.').next(),
            Some("docx" | "pptx" | "xlsx" | "doc" | "xls" | "ppt" | "docm" | "xlsm" | "pptm")
        )
        || data.starts_with(ZIP)
        || data.starts_with(CFB)
    {
        report.refuse("unchecked");
    }
    // Use magic as well as the suffix so a renamed photo is still inspected.
    let kind = match image::guess_format(data) {
        Ok(image::ImageFormat::Jpeg) => "jpeg",
        Ok(image::ImageFormat::Png) => "png",
        _ if name.ends_with(".png") => "png",
        _ if name.ends_with(".jpg") || name.ends_with(".jpeg") => "jpeg",
        _ if name.starts_with("docprops/thumbnail.")
            || name.split('/').any(|part| part == "media") =>
        {
            report.refuse("unchecked");
            return;
        }
        _ => return,
    };
    super::raster::embedded(data, kind, report);
}

fn relationship(node: roxmltree::Node<'_, '_>, files: &Files, report: &mut Report) {
    let raw_target = node.attribute("Target").unwrap_or("");
    let ty = node
        .attribute("Type")
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ty.as_str() {
        "customxml" => {
            let target = raw_target
                .strip_prefix("../")
                .or_else(|| raw_target.strip_prefix('/'))
                .unwrap_or("");
            if !target.starts_with("customXml/item")
                || target.starts_with("customXml/itemProps")
                || !files.contains_key(target)
            {
                report.refuse("unchecked");
            }
        }
        "customxmlprops" | "package" | "oleobject" => report.refuse("unchecked"),
        "people" => report.refuse("people"),
        "thumbnail" => {
            let target = raw_target.trim_start_matches('/');
            if !target
                .to_ascii_lowercase()
                .starts_with("docprops/thumbnail.")
                || !files.contains_key(target)
            {
                report.refuse("unchecked");
            }
        }
        _ => {}
    }
    let target = raw_target.trim().to_ascii_lowercase();
    let external = node
        .attribute("TargetMode")
        .is_some_and(|m| m.eq_ignore_ascii_case("external"));
    // A leading slash is valid for an internal package part. Only external
    // paths (including relative file links) can name a local file there.
    if target.starts_with("file:")
        || target.starts_with('\\')
        || target.starts_with("//")
        || target.as_bytes().get(1) == Some(&b':')
        || ((external || ty == "attachedtemplate")
            && !target.contains(':')
            && !target.starts_with('#'))
    {
        report.refuse("local_path");
    }
}

// Word files can bind the same namespace to different prefixes.
fn word_attribute(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    [
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
        "http://purl.oclc.org/ooxml/wordprocessingml/main",
    ]
    .iter()
    .any(|&ns| node.has_attribute((ns, name)))
}

fn office(files: &Files, report: &mut Report) -> Result<()> {
    let (part, tag, ty) = match report.format {
        "docx" => ("word/document.xml", "document", "wordprocessingml.document"),
        "xlsx" => ("xl/workbook.xml", "workbook", "spreadsheetml.sheet"),
        "pptx" => (
            "ppt/presentation.xml",
            "presentation",
            "presentationml.presentation",
        ),
        _ => return Err(Error::Unsupported),
    };
    let get = |name: &str| xml(files.get(name).ok_or(Error::Invalid)?);
    let types = get("[Content_Types].xml")?;
    let rels = get("_rels/.rels")?;
    let expected = format!("application/vnd.openxmlformats-officedocument.{ty}.main+xml");
    if get(part)?.root_element().tag_name().name() != tag
        || types.root_element().tag_name().name() != "Types"
        || rels.root_element().tag_name().name() != "Relationships"
        || !types.descendants().any(|n| {
            n.attribute("PartName")
                .is_some_and(|p| p.strip_prefix('/') == Some(part))
                && n.attribute("ContentType").is_some_and(|t| t == expected)
        })
        || !rels.descendants().any(|n| {
            n.attribute("Type")
                .is_some_and(|v| v.ends_with("/officeDocument"))
                && n.attribute("Target")
                    .is_some_and(|v| v.trim_start_matches('/') == part)
        })
    {
        return Err(Error::Invalid);
    }
    for (name, data) in files {
        let lower = name.to_ascii_lowercase();
        if lower.split('/').any(|part| part == "customxml") {
            if report.format != "docx" || !empty_bibliography(name, data, files) {
                report.refuse("unchecked")
            }
            continue;
        }
        check_part(&lower, data, report);
        if lower.contains("signature") {
            report.refuse("signed")
        }
        if lower.contains("comment") || lower.contains("/persons/") {
            report.refuse("comments")
        }
        if lower.contains("revision") || lower.contains("trackedchange") {
            report.refuse("tracked_changes")
        }
        if lower.contains("encrypt") {
            report.refuse("encrypted")
        }
        if lower.starts_with("docprops/")
            && !properties(name)
            && !lower.starts_with("docprops/thumbnail.")
        {
            report.refuse("unknown_properties");
        }
        if !lower.ends_with(".xml") && !lower.ends_with(".rels") {
            continue;
        }
        let doc = xml(data)?;
        for node in doc.descendants().filter(|n| n.is_element()) {
            let tag = node.tag_name().name();
            if tag == "absPath" {
                report.refuse("local_path")
            }
            if tag == "Relationship" && lower.ends_with(".rels") {
                relationship(node, files, report)
            }
            if matches!(tag, "person" | "presenceInfo" | "authorLst" | "author")
                || (tag == "pivotCacheDefinition" && node.has_attribute("refreshedBy"))
                || (tag == "fileSharing" && node.has_attribute("userName"))
                || (tag == "customWorkbookView" && node.has_attribute("name"))
                || (tag == "permStart" && (word_attribute(node, "ed") || node.has_attribute("ed")))
            {
                report.refuse("people")
            }
            if matches!(tag, "mailMerge" | "docVars") {
                report.refuse("unchecked")
            }
            if tag.starts_with("comment") || tag == "threadedComment" {
                report.refuse("comments")
            }
            if matches!(
                tag,
                "ins"
                    | "del"
                    | "delText"
                    | "delInstrText"
                    | "conflictIns"
                    | "conflictDel"
                    | "moveFrom"
                    | "moveTo"
                    | "trackRevisions"
                    | "revision"
                    | "cellIns"
                    | "cellDel"
                    | "cellMerge"
            ) || (report.format == "docx" && word_attribute(node, "author"))
                || tag.ends_with("Change")
                // A custom XML revision can span markup without an ins/del wrapper.
                || (tag.starts_with("customXml")
                    && (tag.ends_with("RangeStart") || tag.ends_with("RangeEnd")))
                || tag.starts_with("moveFromRange")
                || tag.starts_with("moveToRange")
            {
                report.refuse("tracked_changes")
            }
            if tag == "Signature" {
                report.refuse("signed")
            }
            if matches!(
                tag,
                "modifyVerifier"
                    | "writeProtection"
                    | "documentProtection"
                    | "workbookProtection"
                    | "encryptedData"
            ) {
                report.refuse("protected")
            }
            for value in [node.attribute("Type"), node.attribute("ContentType")]
                .into_iter()
                .flatten()
            {
                let ty = value.to_ascii_lowercase();
                if ty.contains("signature") {
                    report.refuse("signed")
                }
                if ty.contains("comment") {
                    report.refuse("comments")
                }
                if ty.contains("revision") {
                    report.refuse("tracked_changes")
                }
                if (ty.ends_with("-properties") || ty.ends_with("-properties+xml"))
                    && !properties(
                        node.attribute("PartName")
                            .or(node.attribute("Target"))
                            .unwrap_or("")
                            .trim_start_matches('/'),
                    )
                {
                    report.refuse("unknown_properties")
                }
            }
        }
        if properties(name) {
            let root = doc.root_element();
            let expected = if name == "docProps/core.xml" {
                "coreProperties"
            } else {
                "Properties"
            };
            if root.tag_name().name() != expected {
                return Err(Error::Invalid);
            }
            for node in doc.root_element().children().filter(|n| n.is_element()) {
                report.field(match node.tag_name().name() {
                    "creator" => "author",
                    "lastModifiedBy" => "last_modified_by",
                    "title" => "title",
                    "subject" => "subject",
                    "keywords" => "keywords",
                    "description" => "description",
                    "created" => "created",
                    "modified" => "modified",
                    "Company" => "company",
                    "Manager" => "manager",
                    "Application" => "application",
                    "property" => "custom_property",
                    _ => "other_property",
                });
            }
        }
    }
    Ok(())
}

pub(super) fn inspect(
    data: &[u8],
    report: &mut Report,
    budget: &mut u64,
    depth: usize,
) -> Result<()> {
    if depth > 3 {
        return Err(Error::Limit);
    }
    let files = unpack(data, budget, report)?;
    if report.format != "zip" {
        return office(&files, report);
    }
    report.refuse("zip_container");
    for (name, bytes) in files {
        report.members += 1;
        let member = super::format(Path::new(&name))
            .and_then(|kind| super::analyze(kind, &bytes, budget, depth + 1));
        match member {
            Ok(inner) => {
                for (field, n) in inner.fields {
                    *report.fields.entry(field).or_default() += n
                }
                report.members += inner.members;
                report.refusals.extend(inner.refusals);
            }
            Err(Error::Limit) => return Err(Error::Limit),
            Err(_) => report.refuse("unverified_member"),
        }
    }
    Ok(())
}

pub(super) fn strip(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    let mut budget = super::LIMIT;
    let mut report = Report::new(kind);
    for (name, bytes) in unpack(data, &mut budget, &mut report)? {
        // Keep package relationships valid. Empty the three standard property
        // parts with fresh roots, preserving no source attributes or comments.
        let content: &[u8] = match name.as_str() {
            "docProps/core.xml" => br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"/>"#,
            "docProps/app.xml" => br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"/>"#,
            "docProps/custom.xml" => br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"/>"#,
            _ => &bytes,
        };
        zip.start_file(name, SimpleFileOptions::default())
            .map_err(|_| Error::Io)?;
        zip.write_all(content).map_err(|_| Error::Io)?;
    }
    Ok(zip.finish().map_err(|_| Error::Io)?.into_inner())
}
