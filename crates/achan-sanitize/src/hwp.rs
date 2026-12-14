use super::{Error, Report, Result};
use serde_json::Value;
use std::{
    fs,
    process::{Command, Stdio},
};

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    let tmp = tempfile::tempdir().map_err(|_| Error::Io)?;
    let source = tmp.path().join(format!("input.{}", report.format));
    let target = tmp.path().join(format!("copy.{}", report.format));
    let receipt = tmp.path().join("report.json");
    fs::write(&source, data).map_err(|_| Error::Io)?;
    let status = Command::new("ahwp")
        .args([
            "redact",
            "--metadata-only",
            "--verify",
            "--dry-run",
            "--report",
        ])
        .arg(&receipt)
        .arg(&source)
        .arg("-o")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| Error::Tool)?;
    if !status.success() {
        return Err(Error::Verification);
    }
    let r: Value = serde_json::from_slice(&super::read(&receipt).map_err(|_| Error::Verification)?)
        .map_err(|_| Error::Verification)?;
    let meta = &r["metadata"];
    if r["contract"] != "hwp-redact-report-v1"
        || r["input_format"] != report.format
        || r["output_format"] != report.format
        || r["dry_run"] != true
        || r["protection"]["writable"] != true
        || meta["verified"] != true
        || !meta["refused_locations"]
            .as_object()
            .is_some_and(|o| o.is_empty())
        || !r["notes"]
            .as_array()
            .is_some_and(|a| a.iter().any(|n| n == "content_not_scanned"))
    {
        return Err(Error::Verification);
    }
    for item in meta["cleared"].as_array().ok_or(Error::Verification)? {
        report.field(match item.as_str() {
            Some("author") => "author",
            Some("last_saved_by") => "last_saved_by",
            _ => "other_property",
        });
    }
    for count in meta["masked"]
        .as_object()
        .ok_or(Error::Verification)?
        .values()
    {
        let n = count
            .as_u64()
            .filter(|&n| n > 0 && n <= super::LIMIT)
            .ok_or(Error::Verification)?;
        *report.fields.entry("masked_property").or_default() += n;
    }
    Ok(())
}
