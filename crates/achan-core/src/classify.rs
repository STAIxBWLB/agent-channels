//! Shadow labels from an external decision tool. This module only reads.
//! No intake, status, delivery or recovery path may use these labels.
use crate::{
    Error, Ledger, Log, Workspace,
    request::object,
    signature::regular,
    workspace::{check_path, overlaps},
};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{ErrorKind, Read},
};

const LABELS: [&str; 4] = ["action", "schedule", "info", "noise"];
const FILE: &str = "shadow-labels.jsonl";
/// Bounds memory. The command message and README state the same limit.
const LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ClassifyError {
    Labels,
    LabelFile,
    LabelSize,
    Period,
    OwnerLedger,
    Workspace(Error),
}

type Result<T> = std::result::Result<T, ClassifyError>;

impl From<Error> for ClassifyError {
    fn from(error: Error) -> Self {
        Self::Workspace(error)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShadowLabel {
    schema: String,
    item_id: String,
    label: String,
    at: String,
}

#[derive(Default, Serialize)]
pub struct LabelCounts {
    pub shadow: usize,
    pub reference: usize,
    pub agreed: usize,
}

/// Counts and the period only. Never add an item ID, a path or a label
/// outside the fixed set, because the report leaves the workspace.
#[derive(Serialize)]
pub struct ClassifyCounts {
    pub since: String,
    pub until: String,
    pub labels: BTreeMap<&'static str, LabelCounts>,
    pub compared: usize,
    pub agreed: usize,
    pub outside_shadow: usize,
    pub outside_reference: usize,
    pub unlabelled: usize,
    pub late: usize,
    pub conflicting: usize,
    pub unrouted: usize,
    pub undated: usize,
}

#[derive(Serialize)]
pub struct ClassifyReport {
    #[serde(flatten)]
    pub counts: ClassifyCounts,
    /// Names this period and these counts in the owner record.
    pub id: String,
    /// True only when an owner record names `id`. Routing does not read it.
    pub live: bool,
}

fn time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.to_utc())
}

fn parse(bytes: &[u8]) -> Result<Vec<(String, String, DateTime<Utc>)>> {
    bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
        .map(|line| {
            let row: ShadowLabel = object(line).ok_or(ClassifyError::Labels)?;
            let at = time(&row.at).ok_or(ClassifyError::Labels)?;
            if row.schema != "inbox-shadow-label/v1"
                || row.item_id.trim().is_empty()
                || row.label.trim().is_empty()
            {
                return Err(ClassifyError::Labels);
            }
            Ok((row.item_id, row.label, at))
        })
        .collect()
}

impl Workspace {
    /// Compare shadow labels with the routing recorded in receipts.
    /// The period is `since <= ts < until`, in RFC 3339 times.
    pub fn classify_report(&self, since: &str, until: &str) -> Result<ClassifyReport> {
        let since = time(since).ok_or(ClassifyError::Period)?;
        let until = time(until).ok_or(ClassifyError::Period)?;
        if since >= until {
            return Err(ClassifyError::Period);
        }
        let receipts = self.receipt_log()?;
        let counts = compare(&receipts, &self.shadow_labels()?, since, until);
        let body = serde_json::to_vec(&counts).map_err(|_| Error::Io)?;
        let id = format!("sha256:{:x}", Sha256::digest(body));
        // Issue #1 requires a week of results, not an empty or open period.
        let reviewable =
            counts.compared > 0 && until - since >= TimeDelta::days(7) && until <= Utc::now();
        let live = reviewable
            && self
                .owner_recorded(&format!("classify live {id}"))
                .map_err(|_| ClassifyError::OwnerLedger)?;
        Ok(ClassifyReport { counts, id, live })
    }

    fn shadow_labels(&self) -> Result<Vec<(String, String, DateTime<Utc>)>> {
        let path = self.state.join(FILE);
        if overlaps(&path, &self.receipts) || overlaps(&path, &self.cursors) {
            return Err(Error::Config.into());
        }
        check_path(&path).map_err(|_| ClassifyError::LabelFile)?;
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(ClassifyError::LabelFile),
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        regular(&path, crate::RequestError::Io)
            .map_err(|_| ClassifyError::LabelFile)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ClassifyError::LabelFile)?;
        if bytes.len() as u64 > LIMIT {
            return Err(ClassifyError::LabelSize);
        }
        parse(&bytes)
    }

    fn receipt_log(&self) -> Result<Ledger> {
        check_path(&self.receipts)?;
        Ok(crate::workspace::log(&self.receipts, Log::Receipts)?)
    }
}

fn compare(
    receipts: &Ledger,
    shadow: &[(String, String, DateTime<Utc>)],
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> ClassifyCounts {
    let mut counts = ClassifyCounts {
        since: since.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        until: until.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        labels: LABELS.map(|label| (label, LabelCounts::default())).into(),
        compared: 0,
        agreed: 0,
        outside_shadow: 0,
        outside_reference: 0,
        unlabelled: 0,
        late: 0,
        conflicting: 0,
        unrouted: 0,
        undated: 0,
    };
    let text = |row: &Json, key: &str| {
        row[key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    let mut routed: HashMap<String, (DateTime<Utc>, String)> = HashMap::new();
    for row in receipts.rows() {
        if !matches!(row["event"].as_str(), Some("route" | "close" | "reject")) {
            continue;
        }
        let (Some(id), Some(reference)) = (text(row, "item_id"), text(row, "classification"))
        else {
            continue;
        };
        let Some(at) = row["ts"].as_str().and_then(time) else {
            counts.undated += 1;
            continue;
        };
        // A receipt after the period cannot change a report already reviewed.
        if at < until && routed.get(&id).is_none_or(|(latest, _)| at >= *latest) {
            routed.insert(id, (at, reference));
        }
    }
    let mut labels: HashMap<&str, Vec<(&str, DateTime<Utc>)>> = HashMap::new();
    for (id, label, at) in shadow {
        labels.entry(id).or_default().push((label, *at));
    }
    counts.unrouted = labels
        .iter()
        .filter(|(id, rows)| {
            !routed.contains_key(**id) && rows.iter().any(|(_, at)| since <= *at && *at < until)
        })
        .count();
    for (id, (at, reference)) in routed.iter().filter(|(_, (at, _))| *at >= since) {
        let Some(rows) = labels.get(id.as_str()) else {
            counts.unlabelled += 1;
            continue;
        };
        // A label written after routing may only repeat the known answer.
        let earlier: BTreeSet<_> = rows
            .iter()
            .filter(|(_, labelled)| labelled < at)
            .map(|(label, _)| *label)
            .collect();
        let mut earlier = earlier.into_iter();
        let label = match (earlier.next(), earlier.next()) {
            (None, _) => {
                counts.late += 1;
                continue;
            }
            (Some(label), None) => label,
            _ => {
                counts.conflicting += 1;
                continue;
            }
        };
        counts.compared += 1;
        match counts.labels.get_mut(label) {
            Some(row) => {
                row.shadow += 1;
                if label == reference {
                    row.agreed += 1;
                    counts.agreed += 1;
                }
            }
            None => counts.outside_shadow += 1,
        }
        match counts.labels.get_mut(reference.as_str()) {
            Some(row) => row.reference += 1,
            None => counts.outside_reference += 1,
        }
    }
    counts
}
