//! Local outbox copies are never requests, approvals or delivery evidence.
use super::*;
use crate::workspace::{overlaps, relative};
use unicode_normalization::UnicodeNormalization;

pub(super) fn private(path: &Path) -> Result<()> {
    check_path(path).map_err(|_| Held)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path
            .symlink_metadata()
            .map_err(|_| Held)?
            .permissions()
            .mode()
            & 0o077
            != 0
        {
            return Err(Held);
        }
    }
    Ok(())
}

/// Inspect the exact copy that will be published. The original is only read.
/// An interrupted publication can be completed by repeating the same request.
pub fn stage_copy(
    root: &Path,
    source: &Path,
    name: Option<&str>,
    inspect: Inspector,
) -> Result<Value> {
    let original = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(InvalidInput)?;
    let name = name.unwrap_or(original);
    let ext = source.extension().ok_or(InvalidInput)?;
    if !relative(source)
        || !single(name)
        || !valid(name)
        || name.starts_with('.')
        || !Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        || overlaps(source, Path::new("delivery"))
        || overlaps(source, Path::new("operator"))
    {
        return Err(InvalidInput);
    }
    check_path(root).map_err(|_| InvalidInput)?;
    let ws = Workspace::load_unlinked(root).map_err(|_| InvalidInput)?;
    let dir = ws.base.join("delivery");
    if overlaps(&dir, &ws.root) {
        return Err(InvalidInput);
    }
    let _lock = ws.lock().map_err(|_| Held)?;
    let bytes =
        read_once(&ws.base.join(source), 64 * LIMIT, RequestError::Io).map_err(|_| InvalidInput)?;
    ensure_dir(&dir)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let scratch = builder.tempdir_in(&dir).map_err(|_| Held)?;
    let tmp = scratch.path().join("files");
    ensure_dir(&tmp)?;
    let copy = tmp.join(name);
    publish(&copy, &bytes)?;
    // Reuse the format allowlist and clean-report contract of prepare/send.
    let checked = attachments(scratch.path(), vec![name.into()], inspect)?
        .pop()
        .ok_or(UncleanAttachment)?;
    if checked.sha256 != digest(&bytes) {
        return Err(Changed);
    }
    let files = dir.join("files");
    let records = dir.join("staged");
    ensure_dir(&files)?;
    ensure_dir(&records)?;
    let target = files.join(name);
    let key = format!(
        "{:x}",
        Sha256::digest(name.to_lowercase().nfc().collect::<String>())
    );
    let receipt = records.join(format!("{key}.json"));
    let record = encode(&json!({
        "schema":"achan-staged/v1", "name_hash":digest(name.as_bytes()),
        "sha256":checked.sha256, "size":bytes.len()
    }))?;
    let recorded = matches_record(&receipt, &record)?;
    if recorded {
        private(&receipt)?;
    }
    let exists = present(&target)?;
    if !exists {
        crate::item::publish(&copy, &target).map_err(|_| Held)?;
    }
    private(&target)?;
    if read_once(&target, 64 * LIMIT, RequestError::Io).map_err(|_| Held)? != bytes {
        return Err(Changed);
    }
    if !recorded {
        let staged_record = scratch.path().join("receipt.json");
        publish(&staged_record, &record)?;
        crate::item::publish(&staged_record, &receipt).map_err(|_| Held)?;
    }
    Ok(json!({
        "ok":true, "reason":if exists && recorded { "already_staged" } else { "staged" },
        "message":"Verified a clean local attachment copy. Nothing was sent.",
        "next":"Use the staged basename in the delivery request, then run achan prepare.",
        "sha256":checked.sha256, "bytes":bytes.len()
    }))
}
