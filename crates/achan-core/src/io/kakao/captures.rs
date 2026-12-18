//! Reconcile a full manifest snapshot, including rewrites. Remote saved_path
//! and sender fields are never inputs to local path resolution or attribution.
use super::{Asset, Error, Result, SCAN_LIMIT, asset, optional};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Default, Serialize)]
pub struct Captures {
    pub linked: usize,
    pub inferred: usize,
    pub unmatched: usize,
    pub oversized: usize,
    pub over_budget: usize,
    pub ambiguous: usize,
    pub malformed: usize,
    pub pending: bool,
    #[serde(skip)]
    pub(super) files: BTreeMap<String, Vec<u8>>,
}

#[derive(Deserialize)]
struct Capture {
    schema: String,
    room_slug: String,
    chat: String,
    name: String,
    message_id: Option<String>,
    size_bytes: Option<u64>,
    sha256: Option<String>,
    #[serde(default)]
    adopted: bool,
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name == name.trim()
        && !name.contains(['/', '\\', ':'])
        && !name.contains(char::is_control)
        && !name.eq_ignore_ascii_case("verified.json")
}

fn file_names(message: &Value) -> impl Iterator<Item = &str> {
    message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["type"] == "file")
        .map(|a| a["name"].as_str().unwrap_or_default())
}

pub(super) fn reconcile(
    root: &Path,
    messages: &BTreeMap<String, Value>,
    retained: &BTreeMap<String, Value>,
) -> Result<Captures> {
    let mut out = Captures::default();
    let Some(manifest) = optional(&root.join("bus/media/captured.jsonl"))? else {
        return Ok(out);
    };
    let intake = root.join("intake");
    let verified: BTreeMap<String, String> = match optional(&intake.join("verified.json"))? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?,
        None => BTreeMap::new(),
    };

    // Count candidates before linking. A later row may invalidate an earlier one.
    let mut names = BTreeMap::<String, usize>::new();
    let mut rows = Vec::new();
    for line in manifest.split_inclusive(|&b| b == b'\n') {
        if !line.ends_with(b"\n") {
            out.pending = true;
            break;
        }
        let row = match serde_json::from_slice::<Capture>(line) {
            Ok(row)
                if line.trim_ascii_start().starts_with(b"{")
                    && row.schema == "kakao-file/v1"
                    && !row.room_slug.trim().is_empty()
                    && !row.chat.trim().is_empty() =>
            {
                row
            }
            _ => {
                out.malformed += 1;
                continue;
            }
        };
        if row.name.contains(['/', '\\']) || matches!(row.name.as_str(), "." | "..") {
            return Err(Error::Isolation);
        }
        *names.entry(row.name.to_lowercase()).or_default() += 1;
        rows.push(row);
    }
    // A manifest has no directory date. Resolve the entire (slug, ID) set
    // before checking file names, chat, or the day-specific verified hash.
    let mut claims = BTreeMap::new();
    for row in &rows {
        if let Some(id) = row.message_id.as_deref() {
            *claims.entry((row.room_slug.as_str(), id)).or_insert(0usize) += 1;
        }
    }
    let mut candidates = BTreeMap::<_, Vec<_>>::new();
    // A transient sync gap cannot disambiguate two days. Retained rows
    // may veto a link, but only a row in the current scan may receive one.
    let missing = retained
        .iter()
        .filter(|(key, _)| !messages.contains_key(*key));
    for (handle, message) in messages.iter().chain(missing) {
        let slug = message["room_slug"].as_str().ok_or(Error::Invalid)?;
        let id = message["id"].as_str().ok_or(Error::Invalid)?;
        candidates
            .entry((slug, id))
            .or_default()
            .push((handle, message));
        for name in file_names(message) {
            *names.entry(name.to_lowercase()).or_default() += 1;
        }
    }
    let mut budget = SCAN_LIMIT;
    for row in &rows {
        if row.adopted {
            out.inferred += 1;
            continue;
        }
        let Some(id) = row.message_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            out.unmatched += 1;
            continue;
        };
        let target = (row.room_slug.as_str(), id);
        let Some(matches) = candidates.get(&target) else {
            out.unmatched += 1;
            continue;
        };
        let &[(handle, message)] = matches.as_slice() else {
            out.ambiguous += 1;
            continue;
        };
        // Exactly one manifest claim and one matching envelope may share a name.
        if claims[&target] != 1
            || names[&row.name.to_lowercase()] > 2
            || (!message["chat"].is_null() && message["chat"] != row.chat)
            || message["attachments"]
                .as_array()
                .is_some_and(|a| a.len() > 1)
        {
            out.ambiguous += 1;
            continue;
        }
        if !messages.contains_key(handle) {
            out.unmatched += 1;
            continue;
        }
        let local = verified.get(handle);
        let expected = row.sha256.as_ref().or(local);
        if !safe_name(&row.name)
            || file_names(message).next() != Some(row.name.as_str())
            || expected.is_none()
            || row.size_bytes.is_none()
            || (local.is_some() && local != expected)
        {
            out.unmatched += 1;
            continue;
        }
        let bytes = match asset(&intake.join(&row.name), row.size_bytes, &mut budget)? {
            Asset::Bytes(bytes) => bytes,
            held => {
                out.oversized += usize::from(matches!(held, Asset::Oversized));
                out.over_budget += usize::from(matches!(held, Asset::OverBudget));
                out.unmatched += 1;
                continue;
            }
        };
        if row.size_bytes != Some(bytes.len() as u64)
            || expected != Some(&format!("{:x}", Sha256::digest(&bytes)))
        {
            out.unmatched += 1;
            continue;
        }
        out.files.insert(handle.clone(), bytes);
        out.linked += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn kakao_over_budget_candidate_does_not_block_a_later_file_that_fits() {
        let copy = tempfile::tempdir().unwrap();
        let root = copy.path();
        fs::create_dir_all(root.join("bus/media")).unwrap();
        fs::create_dir(root.join("intake")).unwrap();
        let mut messages = BTreeMap::new();
        let mut manifest = String::new();
        let large = vec![b'a'; 8 * 1024 * 1024 - 1];
        let large_hash = format!("{:x}", Sha256::digest(&large));
        // Four files leave four bytes. The fifth needs five. The sixth fits.
        for i in 0..6 {
            let id = format!("file-{i}");
            let name = format!("{id}.txt");
            let bytes: &[u8] = match i {
                4 => b"12345",
                5 => b"1234",
                _ => &large,
            };
            let digest = if i < 4 {
                large_hash.clone()
            } else {
                format!("{:x}", Sha256::digest(bytes))
            };
            fs::write(root.join("intake").join(&name), bytes).unwrap();
            messages.insert(
                id.clone(),
                json!({"id":id,"room_slug":"alpha","chat":"Fixture A",
                "attachments":[{"type":"file","name":name}]}),
            );
            let claim = json!({"schema":"kakao-file/v1","chat":"Fixture A","room_slug":"alpha",
                "message_id":id,"name":name,"sha256":digest,"size_bytes":bytes.len()});
            manifest.push_str(&format!("{claim}\n"));
        }
        fs::write(root.join("bus/media/captured.jsonl"), manifest).unwrap();
        let report = reconcile(root, &messages, &BTreeMap::new()).unwrap();
        assert_eq!(report.linked, 5);
        assert_eq!(report.unmatched, 1);
        assert_eq!(report.over_budget, 1);
        assert!(!report.files.contains_key("file-4"));
        assert_eq!(report.files["file-5"], b"1234");
    }
}
