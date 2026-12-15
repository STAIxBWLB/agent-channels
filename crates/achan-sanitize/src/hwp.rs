use super::{Error, Report, Result};
use serde_json::Value;
use std::{
    fs,
    process::{Command, Stdio},
};

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    run(data, report, true).map(|_| ())
}

pub(super) fn strip(data: &[u8], kind: &'static str) -> Result<Vec<u8>> {
    run(data, &mut Report::new(kind), false)
}

fn run(data: &[u8], report: &mut Report, dry_run: bool) -> Result<Vec<u8>> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("achan-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let tmp = builder.tempdir().map_err(|_| Error::Io)?;
    let source = tmp.path().join(format!("input.{}", report.format));
    let target = tmp.path().join(format!("copy.{}", report.format));
    let receipt = tmp.path().join("report.json");
    fs::write(&source, data).map_err(|_| Error::Io)?;
    let mut tool = Command::new("ahwp");
    tool.args(["redact", "--metadata-only", "--verify"]);
    if dry_run {
        tool.arg("--dry-run");
    }
    let status = tool
        .arg("--report")
        .arg(&receipt)
        .arg(&source)
        .arg("-o")
        .arg(&target)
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
        || r["schema_version"] != "1.0"
        || r["total"] != 0
        || !["reasons", "unclassified"]
            .iter()
            .all(|key| r["protection"][key].as_array().is_some_and(Vec::is_empty))
        || r["input_format"] != report.format
        || r["output_format"] != report.format
        || r["dry_run"] != dry_run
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
    for (key, categories) in meta["masked"].as_object().ok_or(Error::Verification)? {
        let field = match key.as_str() {
            "title" => "title",
            "subject" => "subject",
            "keywords" => "keywords",
            "description" => "description",
            _ => return Err(Error::Verification),
        };
        for count in categories
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or(Error::Verification)?
            .values()
        {
            let n = count
                .as_u64()
                .filter(|&n| n > 0 && n <= super::LIMIT)
                .ok_or(Error::Verification)?;
            *report.fields.entry(field).or_default() += n;
        }
    }
    if dry_run {
        Ok(Vec::new())
    } else {
        super::read(&target).map_err(|_| Error::Verification)
    }
}
