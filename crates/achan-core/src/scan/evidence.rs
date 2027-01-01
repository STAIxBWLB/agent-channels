//! Evidence for the read-only residual count. Never authorize cleanup from this view.
use super::{DOCUMENT_LIMIT, check_path, item_id_matches, relative};
use crate::{
    Error, Manifest, RequestError, Result, Workspace, item::file_hash, signature::read_bounded,
    workspace::terminal_name_matches,
};
use serde::Serialize;
use serde_norway::Value;
use std::{collections::HashSet, path::Path};

#[derive(Default, Serialize)]
pub(super) struct Evidence {
    #[serde(skip)]
    pub(super) carried: HashSet<String>,
    missing_manifests: usize,
    empty_manifests: usize,
    partial_manifests: usize,
    hashed_raw_files: usize,
    unverified_files: usize,
}

impl Evidence {
    pub(super) fn record(&mut self, ws: &Workspace, dir: &Path, terminal: bool) -> Result<()> {
        let path = dir.join(&ws.manifest);
        check_path(&path)?;
        let maru = !dir.starts_with(&ws.root);
        if terminal && !path.try_exists()? {
            if !maru {
                self.missing_manifests += 1;
            }
            return Ok(());
        }
        let bytes =
            read_bounded(&path, DOCUMENT_LIMIT, RequestError::Io).map_err(|_| Error::Input)?;
        if terminal && bytes.iter().all(u8::is_ascii_whitespace) {
            if !maru {
                self.empty_manifests += 1;
            }
            return Ok(());
        }

        let manifest = Manifest::parse(&bytes);
        let old;
        let data = match &manifest {
            Ok(item) => item.data(),
            Err(_) if terminal => {
                let Some(doc) = ws.terminal_yaml(dir, &bytes)? else {
                    return Ok(());
                };
                historical(&doc)?;
                old = doc;
                self.partial_manifests += 1;
                &old
            }
            Err(_) => return Err(Error::Manifest),
        };
        if let Some(id) = data.get("id") {
            let id = id.as_str().ok_or(Error::Manifest)?;
            let copy = maru
                && dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| terminal_name_matches(name, id, maru));
            if !copy && !item_id_matches(dir, id) {
                return Err(Error::Manifest);
            }
        }
        let raw = Path::new(&ws.raw);
        for file in data["files"].as_sequence().ok_or(Error::Manifest)? {
            let hash = self.file(dir, raw, file, terminal, data["kind"] == "bundle")?;
            match hash {
                Some(hash) => {
                    self.carried.insert(hash);
                }
                None => self.unverified_files += 1,
            }
        }
        Ok(())
    }

    fn file(
        &mut self,
        dir: &Path,
        raw: &Path,
        file: &Value,
        terminal: bool,
        bundle: bool,
    ) -> Result<Option<String>> {
        // A terminal string may itself be a raw path. Filed destinations
        // and original names are labels only, never paths to open.
        let field = |key: &str| file.get(key).filter(|value| !value.is_null());
        let raw_label = field("path");
        let label = match raw_label {
            Some(path) => path,
            None if terminal => field("filed").or_else(|| field("name")).unwrap_or(file),
            None => return Err(Error::Manifest),
        };
        let location = label.as_str().ok_or(Error::Manifest)?;
        let rel = Path::new(location);
        if !relative(rel) || location.contains(['\\', char::MIN]) {
            return Err(Error::Manifest);
        }
        let local = rel.starts_with(raw) && rel != raw && (file.is_string() || raw_label.is_some());
        if local {
            check_path(&dir.join(rel))?;
        }
        if !terminal && (!local || location.ends_with('/')) {
            return Err(Error::Manifest);
        }
        let hash = match file.get("sha256") {
            None | Some(Value::Null) => "",
            Some(v) => v.as_str().ok_or(Error::Manifest)?,
        };
        let hex = hash.bytes().all(|b| b.is_ascii_hexdigit());
        if hex && hash.len() == 64 {
            return Ok(Some(hash.to_ascii_lowercase()));
        }
        // Old active chat producers wrote a dash for the growing message log.
        let growing_log =
            bundle && file["role"] == "primary" && hash == "-" && rel == raw.join("messages.jsonl");
        if !(terminal || growing_log) {
            return Err(Error::Manifest);
        }
        if !(matches!(hash, "" | "-") || hex && matches!(hash.len(), 16 | 20)) {
            return Err(Error::Manifest);
        }
        if !local || location.ends_with('/') {
            return Ok(None);
        }
        let path = dir.join(rel);
        if terminal && (!path.try_exists()? || path.symlink_metadata()?.is_dir()) {
            return Ok(None);
        }
        // Attachments and growing logs can exceed the manifest size limit.
        let digest = file_hash(&path)?;
        self.hashed_raw_files += 1;
        Ok(Some(digest))
    }
}

// Only the two pre-dedupe terminal layouts may omit required fields.
// An explicitly empty field on a modern item is still a broken record.
fn historical(data: &Value) -> Result<()> {
    let present = |key: &str| data[key].as_str().is_some_and(|s| !s.trim().is_empty());
    let identified = ["id", "status", "provider", "received_at"];
    if data["schema"] != "inbox-item/v1"
        || data.get("dedupe_key").is_some()
        || !present("kind")
        || !present("channel")
        || !(identified.iter().all(|k| present(k))
            || (identified.iter().all(|k| data.get(*k).is_none()) && present("received")))
    {
        return Err(Error::Manifest);
    }
    Ok(())
}
