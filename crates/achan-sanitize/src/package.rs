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
            if tag.starts_with("comment") || tag == "threadedComment" {
                report.refuse("comments")
            }
            if matches!(
                tag,
                "ins"
                    | "del"
                    | "delText"
                    | "moveFrom"
                    | "moveTo"
                    | "trackRevisions"
                    | "revision"
                    | "cellIns"
                    | "cellDel"
            ) || tag.ends_with("Change")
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
                "documentProtection" | "workbookProtection" | "encryptedData"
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
