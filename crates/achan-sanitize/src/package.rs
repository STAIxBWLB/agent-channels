mod identifiers;
mod office;
use super::{Error, Report, Result};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    path::Path,
};
use zip::ZipArchive;

type Files = BTreeMap<String, Vec<u8>>;

// The ZIP reader may consume extra records when decoding the directory.
// Inspect both raw headers. The writer creates fresh headers for every part.
fn check_header(
    data: &[u8],
    offset: u64,
    fixed: usize,
    name_len_at: usize,
    name: &[u8],
    report: &mut Report,
) -> Result<()> {
    let bytes = usize::try_from(offset)
        .ok()
        .and_then(|at| data.get(at..))
        .ok_or(Error::Invalid)?;
    let header = bytes.get(..fixed).ok_or(Error::Invalid)?;
    let lengths = &header[name_len_at..name_len_at + 4];
    let len = u16::from_le_bytes([lengths[0], lengths[1]]) as usize;
    if bytes.get(fixed..fixed + len) != Some(name) {
        report.refuse("unchecked");
    }
    if lengths[2..] != [0, 0] {
        report.field("container_data");
    }
    Ok(())
}

// One expansion budget for all members and descendants. No member is extracted.
fn unpack(data: &[u8], budget: &mut u64, report: &mut Report) -> Result<Files> {
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|_| Error::Invalid)?;
    if zip.len() > 2048 {
        return Err(Error::Limit);
    }
    if !zip.comment().is_empty() {
        report.field("container_data")
    }
    // Only regular OPC archives with a matching, terminal central directory.
    // Compare the actual directory offset as well as the end record signature.
    let end = data
        .len()
        .checked_sub(22 + zip.comment().len())
        .ok_or(Error::Invalid)?;
    let eocd = &data[end..];
    if zip.offset() != 0
        || !eocd.starts_with(&[80, 75, 5, 6])
        || u16::from_le_bytes(eocd[10..12].try_into().unwrap()) as usize != zip.len()
        || u32::from_le_bytes(eocd[16..20].try_into().unwrap()) as u64
            != zip.central_directory_start()
        || zip.central_directory_start()
            + u32::from_le_bytes(eocd[12..16].try_into().unwrap()) as u64
            != end as u64
    {
        report.refuse("unchecked");
    }
    let mut first = u64::MAX;
    let mut files = Files::new();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let file = zip.by_index(i).map_err(|_| Error::Invalid)?;
        first = first.min(file.header_start());
        check_header(data, file.header_start(), 30, 26, file.name_raw(), report)?;
        check_header(
            data,
            file.central_header_start(),
            46,
            28,
            file.name_raw(),
            report,
        )?;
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
            if report.format != "zip" || file.size() != 0 {
                report.refuse("unchecked");
            }
            continue;
        }
        if !file.comment().is_empty() {
            report.field("container_data")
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
    if !zip.is_empty() && first != 0 {
        report.refuse("unchecked");
    }
    Ok(files)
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
        return office::inspect(&files, report);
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
            "word/settings.xml" | "word/styles.xml" | "word/stylesWithEffects.xml"
            | "word/numbering.xml" | "xl/workbook.xml" => &identifiers::strip(&bytes)?,
            _ => &bytes,
        };
        zip.start_file(name, SimpleFileOptions::default())
            .map_err(|_| Error::Io)?;
        zip.write_all(content).map_err(|_| Error::Io)?;
    }
    Ok(zip.finish().map_err(|_| Error::Io)?.into_inner())
}
