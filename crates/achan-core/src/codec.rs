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

impl Ledger {
    pub fn parse(bytes: &[u8], kind: Log) -> Result<Self> {
        let (schema, key, error) = match kind {
            Log::Receipts => ("inbox-receipt/v1", "event", Error::Receipt),
            Log::Cursors => ("sync-cursor/v1", "channel", Error::Cursor),
        };
        let mut rows = Vec::new();
        for line in bytes.split(|&b| b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            let row: Json = serde_json::from_slice(line).map_err(|_| error)?;
            // Some historical receipts predate the schema tag. An explicitly
            // different schema or malformed record must never be overwritten.
            let tagged = match row.get("schema") {
                Some(value) => value == schema,
                None => matches!(kind, Log::Receipts),
            };
            if !tagged || row[key].as_str().is_none_or(|s| s.trim().is_empty()) {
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
