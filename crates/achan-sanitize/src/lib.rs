//! Offline metadata policy. Never carry paths, parser messages or arbitrary keys into reports.
mod hwp;
mod package;
mod pdf;
mod raster;

use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Input,
    Unsupported,
    Invalid,
    Limit,
    Tool,
    Verification,
    Refused,
    Destination,
    Io,
}

type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Serialize)]
pub struct Report {
    contract: &'static str,
    format: &'static str,
    fields: BTreeMap<&'static str, u64>,
    refusals: BTreeSet<&'static str>,
    members: usize,
    pub clean: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<BTreeMap<&'static str, u64>>,
}

impl Report {
    fn new(kind: &'static str) -> Self {
        Self {
            contract: "doc-sanitize-report-v1",
            format: kind,
            fields: BTreeMap::new(),
            refusals: BTreeSet::new(),
            members: 0,
            clean: false,
            removed: None,
        }
    }

    fn field(&mut self, name: &'static str) {
        *self.fields.entry(name).or_default() += 1;
    }

    fn refuse(&mut self, reason: &'static str) {
        self.refusals.insert(reason);
    }
}

fn format(path: &Path) -> Result<&'static str> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(Error::Unsupported)?;
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Ok("jpeg"),
        "png" => Ok("png"),
        "pdf" => Ok("pdf"),
        "docx" => Ok("docx"),
        "pptx" => Ok("pptx"),
        "xlsx" => Ok("xlsx"),
        "zip" => Ok("zip"),
        "hwp" => Ok("hwp"),
        "hwpx" => Ok("hwpx"),
        _ => Err(Error::Unsupported),
    }
}

fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut abs = root.to_owned();
    for part in path.components() {
        match part {
            Component::Normal(name) if !name.as_encoded_bytes().contains(&b':') => abs.push(name),
            Component::CurDir => continue,
            _ => return Err(Error::Input),
        }
        if abs.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Err(Error::Input);
        }
    }
    Ok(abs)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Error::Input);
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| Error::Input)?
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Io)?;
    if data.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    Ok(data)
}

pub fn inspect(root: &Path, input: &Path) -> Result<Report, Error> {
    let root = root.canonicalize().map_err(|_| Error::Input)?;
    let src = resolve(&root, input)?;
    examine(format(input)?, &read(&src)?)
}

fn analyze(kind: &'static str, data: &[u8], budget: &mut u64, depth: usize) -> Result<Report> {
    let mut report = Report::new(kind);
    match kind {
        "pdf" => pdf::inspect(data, &mut report, budget)?,
        "png" | "jpeg" => raster::inspect(data, &mut report)?,
        "hwp" | "hwpx" => hwp::inspect(data, &mut report)?,
        _ => package::inspect(data, &mut report, budget, depth)?,
    }
    report.clean = report.fields.is_empty() && report.refusals.is_empty();
    Ok(report)
}

fn examine(kind: &'static str, data: &[u8]) -> Result<Report> {
    let mut budget = LIMIT;
    analyze(kind, data, &mut budget, 0)
}

/// The candidate remains private until a second inspection of its on-disk
/// bytes passes. A competing publisher cannot replace an existing destination.
pub fn strip(root: &Path, input: &Path, output: &Path) -> Result<Report, Error> {
    let root = root.canonicalize().map_err(|_| Error::Input)?;
    let src = resolve(&root, input)?;
    let dest = resolve(&root, output).map_err(|_| Error::Destination)?;
    let kind = format(input)?;
    if format(output) != Ok(kind) || dest.symlink_metadata().is_ok() {
        return Err(Error::Destination);
    }
    let parent = dest
        .parent()
        .filter(|p| p.is_dir())
        .ok_or(Error::Destination)?;
    // On Unix serialize workspace writers as for OCR. Windows uses the
    // no-clobber publication below for concurrent destination selection.
    #[cfg(unix)]
    let lock = File::open(&root).map_err(|_| Error::Io)?;
    #[cfg(unix)]
    lock.lock().map_err(|_| Error::Io)?;
    let data = read(&src)?;
    let before = examine(kind, &data)?;
    if !before.refusals.is_empty() {
        return Err(Error::Refused);
    }
    let bytes = match kind {
        "pdf" => pdf::strip(&data)?,
        "jpeg" | "png" => raster::strip(&data, kind)?,
        "docx" | "xlsx" | "pptx" => package::strip(&data, kind)?,
        "hwp" | "hwpx" => hwp::strip(&data, kind)?,
        _ => return Err(Error::Refused),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::Io)?;
    tmp.write_all(&bytes)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| Error::Io)?;
    let reopened = read(tmp.path()).map_err(|_| Error::Verification)?;
    if reopened != bytes || reopened.is_empty() {
        return Err(Error::Verification);
    }
    let mut verified = examine(kind, &reopened).map_err(|_| Error::Verification)?;
    if !verified.clean || read(&src)? != data {
        return Err(Error::Verification);
    }
    verified.removed = Some(before.fields);
    tmp.persist_noclobber(dest)
        .map_err(|_| Error::Destination)?;
    Ok(verified)
}

// Shared by OPC external relationships and PDF URI actions. Parsing is local.
fn external(target: &str, report: &mut Report) {
    let parsed = fluent_uri::Uri::parse(target).ok();
    let scheme = parsed
        .as_ref()
        .map(|uri| uri.scheme().as_str().to_ascii_lowercase());
    match scheme.as_deref() {
        Some("http" | "https")
            if parsed
                .as_ref()
                .and_then(|u| u.authority())
                .is_some_and(|a| !a.host().is_empty()) =>
        {
            return;
        }
        Some("mailto")
            if parsed.is_some_and(|u| u.authority().is_none() && !u.path().as_str().is_empty()) =>
        {
            return;
        }
        None | Some("file") => report.refuse("local_path"),
        Some(s) if s.len() == 1 => report.refuse("local_path"),
        _ => {}
    }
    report.refuse("unchecked");
}
