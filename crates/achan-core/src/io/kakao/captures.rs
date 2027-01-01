//! Reconcile a full manifest snapshot, including rewrites. Remote saved_path
//! and sender fields are never inputs to local path resolution or attribution.
use super::{Asset, Error, Result, SCAN_LIMIT, asset, optional};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

const UNLINKED_LIMIT: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    NoMessageId,
    MessageNotFound,
    MessageNotInScan,
    NameNotAccepted,
    NoFileAttachment,
    NameMismatch,
    NoDigest,
    NoSize,
    DigestConflict,
    FileMissing,
    Oversized,
    OverBudget,
    SizeMismatch,
    DigestMismatch,
}

#[derive(Serialize)]
struct Unlinked {
    line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    reason: Reason,
}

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
    unlinked: Vec<Unlinked>,
    unlinked_truncated: bool,
    #[serde(skip)]
    pub(super) files: BTreeMap<String, Vec<u8>>,
}

impl Captures {
    fn record_unlinked(&mut self, line: usize, handle: Option<&str>, reason: Reason) {
        self.unmatched += 1;
        match reason {
            Reason::Oversized => self.oversized += 1,
            Reason::OverBudget => self.over_budget += 1,
            _ => {}
        }
        if self.unlinked.len() == UNLINKED_LIMIT {
            self.unlinked_truncated = true;
            return;
        }
        self.unlinked.push(Unlinked {
            line,
            handle: handle.map(str::to_owned),
            reason,
        });
    }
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
    for (index, line) in manifest.split_inclusive(|&b| b == b'\n').enumerate() {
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
        rows.push((index + 1, row));
    }
    // A manifest has no directory date. Resolve the entire (slug, ID) set
    // before checking file names, chat, or the day-specific verified hash.
    let mut claims = BTreeMap::new();
    for (_, row) in &rows {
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
    for (line, row) in &rows {
        if row.adopted {
            out.inferred += 1;
            continue;
        }
        let Some(id) = row.message_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            out.record_unlinked(*line, None, Reason::NoMessageId);
            continue;
        };
        let target = (row.room_slug.as_str(), id);
        let Some(matches) = candidates.get(&target) else {
            out.record_unlinked(*line, None, Reason::MessageNotFound);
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
        let mut unlinked = |reason| out.record_unlinked(*line, Some(handle), reason);
        if !messages.contains_key(handle) {
            unlinked(Reason::MessageNotInScan);
            continue;
        }
        if !safe_name(&row.name) {
            unlinked(Reason::NameNotAccepted);
            continue;
        }
        let Some(name) = file_names(message).next() else {
            unlinked(Reason::NoFileAttachment);
            continue;
        };
        if name != row.name {
            unlinked(Reason::NameMismatch);
            continue;
        }
        let local = verified.get(handle);
        let Some(expected) = row.sha256.as_ref().or(local) else {
            unlinked(Reason::NoDigest);
            continue;
        };
        let Some(size) = row.size_bytes else {
            unlinked(Reason::NoSize);
            continue;
        };
        if local.is_some_and(|digest| digest != expected) {
            unlinked(Reason::DigestConflict);
            continue;
        }
        match asset(&intake.join(&row.name), row.size_bytes, &mut budget)? {
            Asset::Missing => unlinked(Reason::FileMissing),
            Asset::Oversized => unlinked(Reason::Oversized),
            Asset::OverBudget => unlinked(Reason::OverBudget),
            Asset::Bytes(bytes) if size != bytes.len() as u64 => unlinked(Reason::SizeMismatch),
            Asset::Bytes(bytes) if *expected != format!("{:x}", Sha256::digest(&bytes)) => {
                unlinked(Reason::DigestMismatch);
            }
            Asset::Bytes(bytes) => {
                out.files.insert(handle.clone(), bytes);
                out.linked += 1;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn unlinked_rows_report_only_the_line_handle_and_first_failure() {
        let copy = crate::linkless_tempdir();
        let root = copy.path();
        fs::create_dir_all(root.join("bus/media")).unwrap();
        let intake = root.join("intake");
        fs::create_dir(&intake).unwrap();
        let mut messages = BTreeMap::new();
        let mut retained = BTreeMap::new();
        let mut verified = BTreeMap::new();
        let mut manifest = String::from("malformed\n");
        let mut expected = Vec::new();
        let digest = format!("{:x}", Sha256::digest(b"different contents"));
        for (i, reason) in [
            "no_message_id",
            "message_not_found",
            "message_not_in_scan",
            "name_not_accepted",
            "no_file_attachment",
            "name_mismatch",
            "no_digest",
            "no_size",
            "digest_conflict",
            "file_missing",
            "oversized",
            "size_mismatch",
            "digest_mismatch",
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("private-{i}.txt");
            let id = format!("private-id-{i}");
            let handle = format!("{:x}", Sha256::digest(id.as_bytes()));
            let mut msg = json!({"id":id,"room_slug":"private-room","chat":"private-chat",
                "text":"private message","attachments":[{"type":"file","name":name}]});
            let mut row = json!({"schema":"kakao-file/v1","room_slug":"private-room",
                "chat":"private-chat","message_id":id,"name":name,"size_bytes":3,"sha256":digest});
            let mut entry = json!({"line":i+2,"reason":reason});
            if !matches!(reason, "no_message_id" | "message_not_found") {
                entry["handle"] = json!(handle);
            }
            match reason {
                "no_message_id" => row["message_id"] = json!("  "),
                "message_not_found" => row["room_slug"] = json!("other-room"),
                "message_not_in_scan" => row["name"] = json!(".unsafe"),
                "name_not_accepted" => row["name"] = json!("VeRiFiEd.JsOn"),
                "no_file_attachment" => msg["attachments"][0]["type"] = json!("image"),
                "name_mismatch" => msg["attachments"][0]["name"] = json!("another.txt"),
                "no_digest" => {
                    row["sha256"] = Value::Null;
                    row["size_bytes"] = Value::Null;
                }
                "no_size" => row["size_bytes"] = Value::Null,
                "digest_conflict" => {
                    verified.insert(handle.clone(), "0".repeat(64));
                }
                "file_missing" => {}
                "oversized" | "size_mismatch" | "digest_mismatch" => {
                    fs::write(intake.join(&name), b"abc").unwrap();
                    if reason == "oversized" {
                        row["size_bytes"] = json!(8 * 1024 * 1024 + 1);
                    } else if reason == "size_mismatch" {
                        row["size_bytes"] = json!(4);
                    }
                }
                _ => unreachable!(),
            }
            if reason == "message_not_in_scan" {
                retained.insert(handle, msg);
            } else {
                messages.insert(handle, msg);
            }
            manifest.push_str(&format!("{row}\n"));
            expected.push(entry);
        }
        fs::write(intake.join("verified.json"), json!(verified).to_string()).unwrap();
        fs::write(root.join("bus/media/captured.jsonl"), manifest).unwrap();
        let report = reconcile(root, &messages, &retained).unwrap();
        assert_eq!(report.unmatched, expected.len());
        assert_eq!(report.malformed, 1);
        assert_eq!(report.oversized, 1);
        assert_eq!(report.linked, 0);
        let output = json!(report);
        assert_eq!(output["unlinked"], json!(expected));
        assert_eq!(output["unlinked_truncated"], false);
        let encoded = output.to_string();
        for private in ["private-", "private message", "VeRiFiEd.JsOn", &digest] {
            assert!(!encoded.contains(private));
        }
    }

    #[test]
    fn unlinked_limit_preserves_counts_and_later_links() {
        let copy = crate::linkless_tempdir();
        let root = copy.path();
        fs::create_dir_all(root.join("bus/media")).unwrap();
        fs::create_dir(root.join("intake")).unwrap();
        fs::write(root.join("intake/ok.txt"), "ok").unwrap();
        let handle = "a".repeat(64);
        let digest = format!("{:x}", Sha256::digest(b"ok"));
        fs::write(
            root.join("intake/verified.json"),
            json!({&handle:digest}).to_string(),
        )
        .unwrap();
        let messages = BTreeMap::from([
            (
                handle.clone(),
                json!({"room_slug":"room","id":"ok",
                    "attachments":[{"type":"file","name":"ok.txt"}]}),
            ),
            (
                "b".repeat(64),
                json!({"room_slug":"room","id":"other","chat":"different chat"}),
            ),
        ]);
        let missing = json!({"schema":"kakao-file/v1","room_slug":"room","chat":"chat","name":"a"});
        let mut inferred = missing.clone();
        inferred["adopted"] = json!(true);
        let mut ambiguous = missing.clone();
        ambiguous["message_id"] = json!("other");
        let mut linked = missing.clone();
        linked["message_id"] = json!("ok");
        linked["name"] = json!("ok.txt");
        linked["size_bytes"] = json!(2);
        for n in [0, 100, 101, 103] {
            let rows = format!("{missing}\n").repeat(n);
            fs::write(
                root.join("bus/media/captured.jsonl"),
                format!("{inferred}\n{rows}{ambiguous}\n{linked}\n{{"),
            )
            .unwrap();
            let report = reconcile(root, &messages, &BTreeMap::new()).unwrap();
            assert_eq!(report.inferred, 1);
            assert_eq!(report.ambiguous, 1);
            assert_eq!(report.unmatched, n);
            assert!(report.pending);
            assert_eq!(report.linked, 1);
            assert_eq!(report.files[&handle], b"ok");
            let output = json!(report);
            assert_eq!(output["unlinked_truncated"], n > 100);
            let expected: Vec<_> = (0..n.min(100))
                .map(|i| json!({"line":i+2,"reason":"no_message_id"}))
                .collect();
            assert_eq!(output["unlinked"], json!(expected));
        }
    }

    #[test]
    fn kakao_over_budget_candidate_does_not_block_a_later_file_that_fits() {
        let copy = crate::linkless_tempdir();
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
        let output = json!(report);
        assert_eq!(
            output["unlinked"],
            json!([{"line":5,"handle":"file-4","reason":"over_budget"}])
        );
        assert_eq!(output["unlinked_truncated"], false);
    }
}
