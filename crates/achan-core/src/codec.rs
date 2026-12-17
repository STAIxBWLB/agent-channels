use crate::{Error, Result};
use serde_json::Value as Json;
use serde_norway::Value as Yaml;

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

// Historical shapes are evidence only. Never synthesize an event, even in
// the decoded view used by diagnostics and by recovery.
fn valid_receipt(row: &Json) -> bool {
    let tagged = match row.get("schema") {
        Some(schema) if schema == "inbox-receipt/v1" => true,
        Some(_) => return false,
        None => false,
    };
    if let Some(event) = row.get("event") {
        return nonblank(event);
    }

    let times = ["at", "ts", "processed_at"];
    if !nonblank(&row["channel"])
        || !times.iter().any(|k| row.get(k).is_some())
        || times.iter().filter_map(|k| row.get(k)).any(|v| {
            v.as_str()
                .is_none_or(|s| chrono::DateTime::parse_from_rfc3339(s).is_err())
        })
        || [
            "id",
            "item_id",
            "provider",
            "dedupe_key",
            "action",
            "status",
            "src",
            "dst",
        ]
        .iter()
        .filter_map(|k| row.get(k))
        .any(|v| !nonblank(v))
        || ["items", "files", "destinations"]
            .iter()
            .filter_map(|k| row.get(k))
            .any(|v| !names(v))
    {
        return false;
    }
    match (tagged, row.get("action")) {
        (false, None) => {
            nonblank(&row["status"]) && (nonblank(&row["id"]) || nonblank(&row["item_id"]))
        }
        (false, Some(action)) => {
            action == "route" && nonblank(&row["src"]) && nonblank(&row["dst"])
        }
        (true, Some(_)) => row["items"].as_array().is_some_and(|items| {
            row.get("count")
                .is_none_or(|n| n.as_u64() == Some(items.len() as u64))
        }),
        (true, None) => nonblank(&row["status"]) && names(&row["destinations"]),
    }
}

impl Ledger {
    pub fn parse(bytes: &[u8], kind: Log) -> Result<Self> {
        let error = match kind {
            Log::Receipts => Error::Receipt,
            Log::Cursors => Error::Cursor,
        };
        let mut rows = Vec::new();
        for line in bytes.split(|&b| b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let row = match kind {
                Log::Receipts => receipt_object(line),
                Log::Cursors => serde_json::from_slice(line),
            }
            .map_err(|_| error.clone())?;
            let valid = match kind {
                Log::Receipts => valid_receipt(&row),
                Log::Cursors => row["schema"] == "sync-cursor/v1" && nonblank(&row["channel"]),
            };
            if !valid {
                return Err(error);
            }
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
