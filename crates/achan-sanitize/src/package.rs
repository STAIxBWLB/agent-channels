mod identifiers;
mod office;
mod removals;
use super::{Error, Report, Result};
use flate2::{Crc, Decompress, FlushDecompress, Status};
use std::{collections::BTreeMap, io::Cursor, path::Path};
use zip::{CompressionMethod, ZipArchive, read::ZipFile};

type Files = BTreeMap<String, Vec<u8>>;

// The ZIP reader may consume extra records when decoding the directory.
// Inspect both raw headers. The writer creates fresh headers for every part.
fn check_header<'a>(
    data: &'a [u8],
    offset: u64,
    central: bool,
    name: &[u8],
    report: &mut Report,
) -> Result<&'a [u8]> {
    let (fixed, name_len_at) = if central { (46, 28) } else { (30, 26) };
    let bytes = usize::try_from(offset)
        .ok()
        .and_then(|at| data.get(at..))
        .ok_or(Error::Invalid)?;
    let header = bytes.get(..fixed).ok_or(Error::Invalid)?;
    let length = |i: usize| u16::from_le_bytes([header[i], header[i + 1]]) as usize;
    let len = length(name_len_at);
    let extra = length(name_len_at + 2);
    let comment = if central { length(32) } else { 0 };
    if bytes.get(fixed..fixed + len) != Some(name) {
        report.refuse("unchecked");
    }
    if extra != 0 {
        report.field("container_data");
    }
    if comment != 0 {
        report.field("container_data");
    }
    bytes
        .get(..fixed + len + extra + comment)
        .ok_or(Error::Invalid)
}

// Bit 3 moves the CRC and sizes into a descriptor after the compressed data.
// Match all three values before consuming either form of the descriptor.
fn descriptor_len(tail: &[u8], local: &[u8], central: &[u8], report: &mut Report) -> u64 {
    const ENCRYPTED: u8 = 1;
    const DESCRIPTOR: u8 = 1 << 3;
    let expected = &central[16..28];
    if (local[6] ^ central[8]) & (ENCRYPTED | DESCRIPTOR) != 0 || local[8..10] != central[10..12] {
        report.refuse("unchecked");
    }
    if central[8] & DESCRIPTOR == 0 {
        if &local[14..26] != expected {
            report.refuse("unchecked");
        }
        return 0;
    }
    if tail
        .strip_prefix(&[80, 75, 7, 8])
        .is_some_and(|rest| rest.starts_with(expected))
    {
        16
    } else if tail.starts_with(expected) {
        12
    } else {
        report.refuse("unchecked");
        0
    }
}

// A ZIP reader can stop at the DEFLATE end marker without consuming the
// declared payload. Decode once, bounded by the remaining expansion budget,
// and verify the exact size and CRC even when the decoder stops early.
fn member_bytes(
    file: &ZipFile<'_, Cursor<&[u8]>>,
    payload: &[u8],
    budget: &mut u64,
    report: &mut Report,
) -> Result<Vec<u8>> {
    *budget = budget.checked_sub(file.size()).ok_or(Error::Limit)?;
    let size = file.size() as usize;
    let bytes = match file.compression() {
        CompressionMethod::Stored if payload.len() == size => payload.to_vec(),
        CompressionMethod::Deflated => {
            let mut decoder = Decompress::new(false);
            let mut bytes = Vec::with_capacity(size + 1);
            let status = decoder
                .decompress_vec(payload, &mut bytes, FlushDecompress::Finish)
                .map_err(|_| Error::Invalid)?;
            if status != Status::StreamEnd || bytes.len() != size {
                return Err(Error::Invalid);
            }
            if decoder.total_in() < file.compressed_size() {
                report.field("container_data");
            }
            bytes
        }
        _ => return Err(Error::Invalid),
    };
    let mut crc = Crc::new();
    crc.update(&bytes);
    if crc.sum() != file.crc32() {
        return Err(Error::Invalid);
    }
    Ok(bytes)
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
    let directory = zip.central_directory_start();
    let mut records = Vec::with_capacity(2 * zip.len() + 1);
    records.push((end as u64, data.len() as u64));
    let mut files = Files::new();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..zip.len() {
        let file = zip.by_index_raw(i).map_err(|_| Error::Invalid)?;
        let local_at = file.header_start();
        let central_at = file.central_header_start();
        let local = check_header(data, local_at, false, file.name_raw(), report)?;
        let central = check_header(data, central_at, true, file.name_raw(), report)?;
        let payload_end = file
            .data_start()
            .checked_add(file.compressed_size())
            .filter(|&at| at <= data.len() as u64)
            .ok_or(Error::Invalid)?;
        let local_end =
            payload_end + descriptor_len(&data[payload_end as usize..], local, central, report);
        if local_end > directory || central_at < directory {
            report.refuse("unchecked");
        }
        records.push((local_at, local_end));
        records.push((central_at, central_at + central.len() as u64));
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
        let payload = &data[file.data_start() as usize..payload_end as usize];
        files.insert(name, member_bytes(&file, payload, budget, report)?);
    }
    // Directory order need not match local record order. Rebuilding the ZIP
    // discards each interior gap. Overlaps and leading bytes remain refused.
    records.sort_unstable();
    let mut cursor = 0;
    for (start, stop) in records {
        if start < cursor || (cursor == 0 && start != 0) {
            report.refuse("unchecked");
        } else if start > cursor {
            report.field("container_data");
        }
        cursor = stop;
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
    let mut files = unpack(data, budget, report)?;
    if report.format != "zip" {
        // Check the original package before discarding any metadata.
        office::inspect(&files, report)?;
        if report.refusals.is_empty() && removals::apply(&mut files, report).is_err() {
            report.refuse("unchecked");
        }
        return Ok(());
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
    let mut files = unpack(data, &mut budget, &mut report)?;
    removals::apply(&mut files, &mut report)?;
    for (name, bytes) in files {
        // Keep package relationships valid. Empty the three standard property
        // parts with fresh roots, preserving no source attributes or comments.
        let content: &[u8] = match name.as_str() {
            "docProps/core.xml" => br#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"/>"#,
            "docProps/app.xml" => br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"/>"#,
            "docProps/custom.xml" => br#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"/>"#,
            _ if name.ends_with(".xml") && name != "[Content_Types].xml" => &identifiers::strip(&bytes)?,
            _ => &bytes,
        };
        zip.start_file(name, SimpleFileOptions::default())
            .map_err(|_| Error::Io)?;
        zip.write_all(content).map_err(|_| Error::Io)?;
    }
    Ok(zip.finish().map_err(|_| Error::Io)?.into_inner())
}
