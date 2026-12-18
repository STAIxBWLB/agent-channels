//! Recorded non-chat reads. Native identifiers and content hashes have different roles.
use super::{Error, Result, Source};
use crate::{io::compare::digest, workspace::single};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

fn fields(row: &Value, allowed: &[&str]) -> Result<()> {
    let object = row.as_object().ok_or(Error::Invalid)?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn required<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.contains(char::is_control))
        .ok_or(Error::Invalid)
}

fn instant(value: &Value) -> Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value.as_str().ok_or(Error::Invalid)?).map_err(|_| Error::Invalid)
}

fn envelope(s: &Source, schema: &str, mut message: Value) -> Value {
    message["provider"] = json!(s.provider);
    message["account"] = json!(s.account);
    message["resource"] = json!(s.resource);
    json!({"schema":schema, "message":message})
}

// Preserve the original header. For matching, accept a single bare or
// bracketed addr-spec, keeping the local part case-sensitive.
fn internet_id(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    let id = raw
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(raw);
    let (local, domain) = id.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !id
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'<' && b != b'>')
    {
        return None;
    }
    Some(format!("{local}@{}", domain.to_ascii_lowercase()))
}

fn mail(s: &Source, row: &Value) -> Result<Value> {
    fields(
        row,
        &[
            "id",
            "thread_id",
            "internet_message_id",
            "sender",
            "subject",
            "sent_at",
            "text",
        ],
    )?;
    required(row, "thread_id")?;
    required(row, "sender")?;
    instant(&row["sent_at"])?;
    let header = &row["internet_message_id"];
    if (!header.is_null() && internet_id(header).is_none()) || !row["subject"].is_string() {
        return Err(Error::Invalid);
    }
    // The Outlook search grant covers metadata. Body access is a separate read.
    if s.operation == "mail.search" {
        if row.get("text").is_some_and(|text| text != "") {
            return Err(Error::Invalid);
        }
    } else if !row["text"].is_string() {
        return Err(Error::Invalid);
    }
    Ok(envelope(s, "mail-msg/v1", row.clone()))
}

/// Return indexes only. Both envelopes retain their original mailbox,
/// native message and thread IDs. Count ambiguity across the entire input.
pub(super) fn pairs(envelopes: &[Value]) -> Vec<(usize, usize)> {
    let mut by_id: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut fallback: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (i, env) in envelopes.iter().enumerate() {
        if env["schema"] != "mail-msg/v1" {
            continue;
        }
        let msg = &env["message"];
        if let Some(id) = internet_id(&msg["internet_message_id"]) {
            by_id.entry(id).or_default().push(i);
        }
        if let (Some(sender), Some(subject), Ok(at), Some(text)) = (
            msg["sender"].as_str(),
            msg["subject"].as_str(),
            instant(&msg["sent_at"]),
            msg["text"].as_str(),
        ) && !subject.trim().is_empty()
            && !text.trim().is_empty()
        {
            fallback
                .entry((sender, subject, at, text))
                .or_default()
                .push(i);
        }
    }
    let message = |i: usize| &envelopes[i]["message"];
    let cross = |i, j| {
        matches!(
            (
                message(i)["provider"].as_str(),
                message(j)["provider"].as_str()
            ),
            (Some("gws"), Some("mso")) | (Some("mso"), Some("gws"))
        )
    };
    let mut result = Vec::new();
    let mut reserved = BTreeSet::new();
    for group in by_id.values() {
        if let &[a, b] = group.as_slice()
            && cross(a, b)
        {
            result.push((a, b));
        }
        // Neither a confirmed pair nor a repeated ID can supply a fallback.
        if group.len() > 1 {
            reserved.extend(group.iter().copied());
        }
    }
    for group in fallback.values() {
        if let &[a, b] = group.as_slice()
            && cross(a, b)
            && !reserved.contains(&a)
            && !reserved.contains(&b)
            && (message(a)["internet_message_id"].is_null()
                || message(b)["internet_message_id"].is_null())
        {
            result.push((a, b));
        }
    }
    result.sort_unstable();
    result
}

fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    single(name)
        && name.len() <= 255
        && name.trim() == name
        && !name.contains(char::is_control)
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains(['<', '>', '"', '|', '?', '*'])
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !matches!(
            stem.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
}

fn file(s: &Source, row: &Value, attachment: bool, download: bool) -> Result<Value> {
    const MAX_BYTES: u64 = 128 * 1024;
    let name = row["filename"].as_str().ok_or(Error::Invalid)?;
    if !safe_name(name) {
        return Err(Error::Unsafe);
    }
    let parent = if attachment {
        fields(
            row,
            &["id", "message_id", "filename", "size", "sha256", "bytes"],
        )?;
        required(row, "message_id")?
    } else {
        fields(
            row,
            &[
                "id", "drive_id", "revision", "filename", "size", "sha256", "bytes",
            ],
        )?;
        if required(row, "drive_id")? != s.resource {
            return Err(Error::Conflict);
        }
        required(row, "revision")?
    };
    let size = row["size"].as_u64().ok_or(Error::Invalid)?;
    let expected = required(row, "sha256")?;
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Digest);
    }
    let native = required(row, "id")?;
    let identity = digest((&s.provider, &s.account, &s.resource, native, parent));
    let mut message = json!({"id":format!("sha256:{identity}"), "native_id":native, "filename":name,
        "size":size, "sha256":expected.to_ascii_lowercase()});
    if attachment {
        message["message_id"] = json!(parent);
    } else {
        message["drive_id"] = json!(s.resource);
        message["revision"] = json!(parent);
    }
    let mut out = envelope(s, "file/v1", message);
    if download {
        let bytes = row["bytes"].as_array().ok_or(Error::Incomplete)?;
        if size > MAX_BYTES || bytes.len() as u64 != size {
            return Err(Error::Incomplete);
        }
        let data = Vec::<u8>::deserialize(&row["bytes"]).map_err(|_| Error::Invalid)?;
        if !format!("{:x}", Sha256::digest(data)).eq_ignore_ascii_case(expected) {
            return Err(Error::Digest);
        }
        out["bytes"] = row["bytes"].clone();
    } else if row.get("bytes").is_some() {
        return Err(Error::Invalid);
    }
    Ok(out)
}

fn record(s: &Source, row: &Value) -> Result<Value> {
    fields(row, &["id", "data"])?;
    let data = &row["data"];
    let keys: &[&str] = match (s.provider.as_str(), s.operation.as_str()) {
        ("gws", "calendar.event.search") | ("mso", "calendar.read") => {
            if instant(&data["end"])? <= instant(&data["start"])? {
                return Err(Error::Invalid);
            }
            &["title", "start", "end"]
        }
        ("gws", "tasks.list") | ("mso", "tasks.planner.read" | "tasks.todo.read") => {
            &["title", "status"]
        }
        ("gws", "people.contacts.read") => &["name", "email"],
        ("mso", "mailbox.settings.read") => &["timezone", "locale"],
        ("mso", "teams.chat.list" | "teams.directory.read") => &["name"],
        ("mso", "teams.channel.list") => {
            let team = required(data, "team_id")?;
            if team != s.resource || s.team.as_deref().is_some_and(|id| id != team) {
                return Err(Error::Conflict);
            }
            &["name", "team_id"]
        }
        ("mso", "onenote.read") => &["title", "text"],
        _ => return Err(Error::Invalid),
    };
    fields(data, keys)?;
    for &key in keys {
        if key == "text" {
            data[key].as_str().ok_or(Error::Invalid)?;
        } else {
            required(data, key)?;
        }
    }
    let mut message = row.clone();
    message["operation"] = json!(s.operation);
    Ok(envelope(s, "provider-record/v1", message))
}

pub(super) fn normalize(s: &Source, row: &Value) -> Result<Value> {
    required(row, "id")?;
    match (s.provider.as_str(), s.operation.as_str()) {
        ("gws", "gmail.search" | "gmail.read" | "gmail.thread.read")
        | ("mso", "mail.search" | "mail.read") => mail(s, row),
        ("gws", "gmail.attachment_download")
        | ("mso", "mail.attachment_download")
        | ("telegram", "attachment.download") => file(s, row, true, true),
        ("gws", "drive.download") | ("mso", "onedrive.download" | "sharepoint.download") => {
            file(s, row, false, true)
        }
        ("gws", "drive.search" | "drive.list" | "drive.metadata")
        | (
            "mso",
            "onedrive.search"
            | "onedrive.list"
            | "onedrive.metadata"
            | "sharepoint.search"
            | "sharepoint.list"
            | "sharepoint.metadata",
        ) => file(s, row, false, false),
        _ => record(s, row),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Case {
        source: Source,
        rows: Vec<Value>,
        envelopes: Vec<Value>,
    }

    fn cases() -> Vec<Case> {
        serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/io/read/records/cases.json"
        ))
        .unwrap()
    }

    fn case(operation: &str) -> Case {
        cases()
            .into_iter()
            .find(|case| case.source.operation == operation)
            .unwrap()
    }

    #[test]
    fn recorded_reads_match_independent_envelopes_and_reject_incomplete_records() {
        let mut covered = BTreeSet::new();
        for case in cases() {
            let s = &case.source;
            assert!(covered.insert((s.provider.clone(), s.operation.clone())));
            s.validate().unwrap();
            let [row] = case.rows.as_slice() else {
                panic!("expected one recorded row")
            };
            let actual = normalize(s, row).unwrap();
            assert_eq!([actual], case.envelopes.as_slice(), "{}", s.operation);
            let mut bad = row.clone();
            let (key, expected) = match case.envelopes[0]["schema"].as_str().unwrap() {
                "mail-msg/v1" => ("thread_id", Error::Invalid),
                "file/v1" if bad.get("bytes").is_some() => ("bytes", Error::Incomplete),
                "file/v1" => ("revision", Error::Invalid),
                "provider-record/v1" => ("data", Error::Invalid),
                _ => panic!("unknown fixture schema"),
            };
            bad.as_object_mut().unwrap().remove(key);
            assert_eq!(normalize(s, &bad), Err(expected), "{}", s.operation);
            bad = row.clone();
            bad["id"] = json!(" ");
            assert_eq!(normalize(s, &bad), Err(Error::Invalid));
        }
        assert_eq!(covered.len(), 31);
    }

    #[test]
    fn primary_or_unique_fallback_pairs_preserve_distinct_native_references() {
        let mut left = case("gmail.read").envelopes.remove(0);
        let mut right = case("mail.read").envelopes.remove(0);
        let mut repeat = left.clone();
        repeat["message"]["id"] = json!("another-native-id");
        assert!(pairs(&[left.clone(), repeat.clone()]).is_empty());
        assert!(pairs(&[left.clone(), repeat.clone(), right.clone()]).is_empty());
        repeat["message"]["internet_message_id"] = json!("another@fixture.invalid");
        right["message"]["internet_message_id"] = json!("sample@Fixture.Invalid");
        let records = vec![left.clone(), repeat.clone(), right.clone()];
        assert_eq!(pairs(&records), [(0, 2)]);
        assert_ne!(records[0]["message"]["id"], records[2]["message"]["id"]);
        right["message"]["internet_message_id"] = json!("<other@fixture.invalid>");
        assert!(pairs(&[left.clone(), right.clone()]).is_empty());

        right["message"]["internet_message_id"] = Value::Null;
        right["message"]["sent_at"] = json!("2026-01-10T03:00:00Z");
        assert_eq!(pairs(&[right.clone(), left.clone()]), [(0, 1)]);
        left["message"]["internet_message_id"] = Value::Null;
        assert_eq!(pairs(&[left.clone(), right.clone()]), [(0, 1)]);
        assert!(pairs(&[left.clone(), right.clone(), repeat]).is_empty());
        for field in ["sender", "subject", "sent_at", "text"] {
            let mut changed = right.clone();
            changed["message"][field] = if field == "sent_at" {
                json!("2026-01-10T03:00:01Z")
            } else {
                json!("different")
            };
            assert!(pairs(&[left.clone(), changed]).is_empty());
        }
    }

    #[test]
    fn rejects_confused_scopes_unknown_operations_and_untyped_records() {
        let mut search = case("mail.search");
        let row = &mut search.rows[0];
        row["text"] = json!("body outside the metadata grant");
        assert_eq!(normalize(&search.source, row), Err(Error::Invalid));
        let mut mail = case("gmail.read");
        mail.rows[0]["internet_message_id"] = json!("<bad id>");
        assert_eq!(normalize(&mail.source, &mail.rows[0]), Err(Error::Invalid));
        let mut list = case("teams.channel.list");
        list.source.team = Some("unrelated".into());
        assert_eq!(normalize(&list.source, &list.rows[0]), Err(Error::Conflict));
        let mut event = case("calendar.read");
        event.rows[0]["data"]["end"] = json!("2026-01-10T11:00:00+09:00");
        assert_eq!(
            normalize(&event.source, &event.rows[0]),
            Err(Error::Invalid)
        );
        let mut task = case("tasks.list");
        task.rows[0]["data"]["unexpected"] = json!("private");
        assert_eq!(normalize(&task.source, &task.rows[0]), Err(Error::Invalid));
        task.source.operation = "tasks.write".to_owned();
        assert_eq!(normalize(&task.source, &task.rows[0]), Err(Error::Invalid));
    }

    #[test]
    fn drive_version_account_and_attachment_parent_scope_file_identity() {
        let Case {
            mut source,
            rows,
            envelopes,
        } = case("drive.download");
        let original = &envelopes[0]["message"]["id"];
        let row = &rows[0];
        let mut changed = row.clone();
        changed["revision"] = json!("r2");
        assert_ne!(
            normalize(&source, &changed).unwrap()["message"]["id"],
            *original
        );
        source.account = "alternative".into();
        assert_ne!(normalize(&source, row).unwrap()["message"]["id"], *original);
        source.account = "sample".into();
        source.resource = "another-drive".into();
        assert_eq!(normalize(&source, row), Err(Error::Conflict));
        changed = row.clone();
        changed["drive_id"] = json!(source.resource);
        assert_ne!(
            normalize(&source, &changed).unwrap()["message"]["id"],
            *original
        );
        let mut part = case("attachment.download");
        part.rows[0]["message_id"] = json!("93");
        let other = normalize(&part.source, &part.rows[0]).unwrap();
        assert_ne!(other["message"]["id"], part.envelopes[0]["message"]["id"]);
    }

    #[test]
    fn no_bytes_for_an_unsafe_partial_or_corrupt_download() {
        let download = case("sharepoint.download");
        let s = &download.source;
        let row = &download.rows[0];
        for name in [
            "../escape",
            "sub/file",
            r"sub\file",
            "a:b",
            "CON.txt",
            ".hidden",
            "sample.",
        ] {
            let mut bad = row.clone();
            bad["filename"] = json!(name);
            assert_eq!(normalize(s, &bad), Err(Error::Unsafe));
        }
        let mut bad = row.clone();
        bad["bytes"].as_array_mut().unwrap().pop();
        assert_eq!(normalize(s, &bad), Err(Error::Incomplete));
        bad["bytes"].as_array_mut().unwrap().push(json!(0));
        assert_eq!(normalize(s, &bad), Err(Error::Digest));
        bad["bytes"][0] = json!(256);
        assert_eq!(normalize(s, &bad), Err(Error::Invalid));
        let mut oversized = row.clone();
        oversized["bytes"] = json!(vec![42u8; 128 * 1024 + 1]);
        oversized["size"] = json!(128 * 1024 + 1);
        assert_eq!(normalize(s, &oversized), Err(Error::Incomplete));
        let mut metadata = s.clone();
        metadata.operation = "sharepoint.metadata".into();
        assert_eq!(normalize(&metadata, row), Err(Error::Invalid));
    }
}
