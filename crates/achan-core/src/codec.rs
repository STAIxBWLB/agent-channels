use crate::{Error, Result, Workspace, workspace::check_path};
use serde::Serialize;
use serde_json::Value as Json;
use serde_norway::Value as Yaml;
use std::{collections::BTreeMap, fs, io::ErrorKind};

/// Keep the source, including comments, alongside the decoded view. Never
/// regenerate historical documents from the subset of fields intake uses.
pub struct Manifest {
    bytes: Vec<u8>,
    data: Yaml,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let data: Yaml = serde_norway::from_slice(bytes).map_err(|_| Error::Manifest)?;
        let manifest = Self {
            bytes: bytes.to_vec(),
            data,
        };
        if manifest.field("schema") != "inbox-item/v1"
            || [
                "id",
                "status",
                "channel",
                "provider",
                "kind",
                "dedupe_key",
                "received_at",
            ]
            .iter()
            .any(|key| manifest.field(key).trim().is_empty())
            || !manifest.data["files"].is_sequence()
        {
            return Err(Error::Manifest);
        }
        Ok(manifest)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn data(&self) -> &Yaml {
        &self.data
    }
    pub(crate) fn field(&self, key: &str) -> &str {
        self.data[key].as_str().unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
pub enum Log {
    Receipts,
    Cursors,
}

pub struct Ledger {
    bytes: Vec<u8>,
    rows: Vec<Json>,
}

// serde_json::Value normally keeps the last value of a repeated field.
// Do not let a second event, schema or ID hide conflicting evidence.
fn receipt_object(line: &[u8]) -> serde_json::Result<Json> {
    use serde::de::{Deserializer, MapAccess, Visitor};
    struct Receipt;
    impl<'de> Visitor<'de> for Receipt {
        type Value = Json;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a receipt object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Json, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some((key, value)) = map.next_entry()? {
                if fields.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate receipt field"));
                }
            }
            Ok(Json::Object(fields))
        }
    }
    let mut decoder = serde_json::Deserializer::from_slice(line);
    let row = decoder.deserialize_map(Receipt)?;
    decoder.end()?;
    Ok(row)
}

fn nonblank(value: &Json) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn names(value: &Json) -> bool {
    value
        .as_array()
        .is_some_and(|a| !a.is_empty() && a.iter().all(nonblank))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum HoldReason {
    Malformed,
    UnknownSchema,
    InvalidEvent,
    MissingScope,
    ConflictingIds,
    InvalidCount,
    CountMismatch,
    InvalidTime,
    InvalidField,
    Incomplete,
}

fn valid_time(value: &Json, allow_date: bool) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if allow_date && text.len() == 10 {
        // The date parser alone accepts unpadded fields and whitespace.
        return chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .is_ok_and(|date| date.to_string() == text);
    }
    chrono::DateTime::parse_from_rfc3339(text).is_ok()
}

fn historical(row: &Json, tagged: bool) -> std::result::Result<(), HoldReason> {
    let mut has_time = false;
    for key in ["at", "ts", "processed_at", "received_at", "done_at"] {
        if let Some(value) = row.get(key) {
            if !valid_time(value, !tagged && key == "processed_at") {
                return Err(HoldReason::InvalidTime);
            }
            has_time |= !tagged || matches!(key, "at" | "ts" | "processed_at");
        }
    }
    for key in [
        "id",
        "item_id",
        "provider",
        "dedupe_key",
        "action",
        "status",
        "src",
        "dst",
    ] {
        if row.get(key).is_some_and(|v| !nonblank(v)) {
            return Err(HoldReason::InvalidField);
        }
    }
    for key in ["items", "files", "destinations"] {
        if let Some(value) = row.get(key) {
            if !tagged && key == "files" && value.is_number() {
                value.as_u64().ok_or(HoldReason::InvalidCount)?;
            } else if !names(value) {
                return Err(HoldReason::InvalidField);
            }
        }
    }

    let has = |key: &str| row.get(key).is_some();
    let evidence = if tagged {
        if has("action") {
            has("items")
        } else {
            has("status") && has("destinations")
        }
    } else {
        (has("status") && (has("id") || has("item_id")))
            || (row["action"] == "route" && has("src") && has("dst"))
    };
    if has_time && evidence {
        Ok(())
    } else {
        Err(HoldReason::Incomplete)
    }
}

// Return the original decoded object, never a reconstructed event. Each
// held row contributes its first failure to the aggregate exactly once.
fn classify_receipt(line: &[u8]) -> std::result::Result<Json, HoldReason> {
    let row = receipt_object(line).map_err(|_| HoldReason::Malformed)?;
    let tagged = match row.get("schema") {
        Some(schema) if schema == "inbox-receipt/v1" => true,
        Some(_) => return Err(HoldReason::UnknownSchema),
        None => false,
    };
    let event = row.get("event");
    if event.is_some_and(|value| !nonblank(value)) {
        return Err(HoldReason::InvalidEvent);
    }
    if event.is_none() && !nonblank(&row["channel"]) {
        return Err(HoldReason::MissingScope);
    }
    if let (Some(id), Some(item_id)) = (row.get("id"), row.get("item_id"))
        && id != item_id
    {
        return Err(HoldReason::ConflictingIds);
    }
    if let Some(count) = row.get("count") {
        let count = count.as_u64().ok_or(HoldReason::InvalidCount)?;
        if let Some(items) = row.get("items") {
            let items = items.as_array().ok_or(HoldReason::InvalidField)?;
            if count != items.len() as u64 {
                return Err(HoldReason::CountMismatch);
            }
        }
    }
    if event.is_none() {
        historical(&row, tagged)?;
    }
    Ok(row)
}

fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
}

#[derive(Default, Serialize)]
pub struct ReceiptDiagnostics {
    total: usize,
    accepted: usize,
    events: usize,
    historical: usize,
    pub held: usize,
    reasons: BTreeMap<HoldReason, usize>,
}

impl Workspace {
    /// Inspect the entire receipt log without exposing a partial Ledger
    /// that could be used for deduplication, writes or recovery.
    pub fn receipt_diagnostics(&self) -> Result<ReceiptDiagnostics> {
        check_path(&self.receipts)?;
        let bytes = match fs::read(&self.receipts) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(ReceiptDiagnostics::default()),
            Err(e) => return Err(e.into()),
        };
        let mut counts = ReceiptDiagnostics::default();
        for line in records(&bytes) {
            counts.total += 1;
            match classify_receipt(line) {
                Ok(row) if row.get("event").is_some() => counts.events += 1,
                Ok(_) => counts.historical += 1,
                Err(reason) => {
                    counts.held += 1;
                    *counts.reasons.entry(reason).or_default() += 1;
                }
            }
        }
        counts.accepted = counts.events + counts.historical;
        Ok(counts)
    }
}

impl Ledger {
    pub fn parse(bytes: &[u8], kind: Log) -> Result<Self> {
        let mut rows = Vec::new();
        for line in records(bytes) {
            let row = match kind {
                Log::Receipts => classify_receipt(line).map_err(|_| Error::Receipt)?,
                Log::Cursors => {
                    let row: Json = serde_json::from_slice(line).map_err(|_| Error::Cursor)?;
                    if row["schema"] != "sync-cursor/v1" || !nonblank(&row["channel"]) {
                        return Err(Error::Cursor);
                    }
                    row
                }
            };
            rows.push(row);
        }
        Ok(Self {
            bytes: bytes.to_vec(),
            rows,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn rows(&self) -> &[Json] {
        &self.rows
    }
}
