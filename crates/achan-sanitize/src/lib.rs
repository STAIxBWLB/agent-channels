//! Offline metadata policy. Never carry paths, parser messages or arbitrary keys into reports.
mod hwp;
mod package;
mod pdf;
mod raster;

use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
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
}

impl Report {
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
    if !path.is_file() {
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
    analyze(format(input)?, &read(&src)?, &mut { LIMIT }, 0)
}

fn analyze(kind: &'static str, data: &[u8], budget: &mut u64, depth: usize) -> Result<Report> {
    let mut report = Report {
        contract: "doc-sanitize-report-v1",
        format: kind,
        fields: BTreeMap::new(),
        refusals: BTreeSet::new(),
        members: 0,
        clean: false,
    };
    match kind {
        "pdf" => pdf::inspect(data, &mut report)?,
        "png" | "jpeg" => raster::inspect(data, &mut report)?,
        "hwp" | "hwpx" => hwp::inspect(data, &mut report)?,
        _ => package::inspect(data, &mut report, budget, depth)?,
    }
    report.clean = report.fields.is_empty() && report.refusals.is_empty();
    Ok(report)
}
