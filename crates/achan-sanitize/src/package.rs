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
        report.field("archive_comment")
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
            report.field("member_comment")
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
    let (part, tag) = match report.format {
        "docx" => ("word/document.xml", "document"),
        "xlsx" => ("xl/workbook.xml", "workbook"),
        "pptx" => ("ppt/presentation.xml", "presentation"),
        _ => return Err(Error::Unsupported),
    };
    let get = |name: &str| xml(files.get(name).ok_or(Error::Invalid)?);
    if get(part)?.root_element().tag_name().name() != tag
        || !get("[Content_Types].xml")?.descendants().any(|n| {
            n.attribute("PartName")
                .is_some_and(|p| p.strip_prefix('/') == Some(part))
                && n.attribute("ContentType")
                    .is_some_and(|t| t.ends_with(".main+xml"))
        })
        || !get("_rels/.rels")?.descendants().any(|n| {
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
                if ty.contains("properties")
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
