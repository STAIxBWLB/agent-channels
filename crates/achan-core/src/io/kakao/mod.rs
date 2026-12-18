//! One-shot synthetic bus consumer. All inputs have fixed roots in a marked
//! copy. The registry cannot supply a relay path, queue or executable.
mod health;

use super::compare;
use crate::{Workspace, import::create_dir, workspace::check_path};
use chrono::{DateTime, Days, FixedOffset, NaiveDate, SecondsFormat};
pub use health::Health;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    Invalid,
    Isolation,
    Unavailable,
    Conflict,
    Mismatch,
    Stale,
    CheckpointLimit,
    Storage,
}
type Result<T> = std::result::Result<T, Error>;
use Error::*;

impl From<compare::Failure> for Error {
    fn from(failure: compare::Failure) -> Self {
        match failure {
            compare::Failure::Mismatch { .. } => Mismatch,
            compare::Failure::Conflict { .. } => Conflict,
            compare::Failure::Isolation => Isolation,
            compare::Failure::Storage => Storage,
            _ => Invalid,
        }
    }
}

fn optional(file: &Path) -> Result<Option<Vec<u8>>> {
    check_path(file).map_err(|_| Isolation)?;
    match file.symlink_metadata() {
        Ok(_) => Ok(Some(compare::read(file)?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Storage),
    }
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    check_path(dir).map_err(|_| Isolation)?;
    let iter = match fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(_) => return Err(Storage),
        Ok(iter) => iter,
    };
    let mut paths = Vec::new();
    for entry in iter {
        let entry = entry.map_err(|_| Storage)?;
        if entry.file_type().map_err(|_| Storage)?.is_symlink() {
            return Err(Isolation);
        }
        if paths.len() >= 4096 {
            return Err(Invalid);
        }
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

fn key(slug: &str, id: &str) -> String {
    compare::identity("fixture", slug, id)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KakaoBus {
    #[serde(skip)]
    root: PathBuf,
    schema: String,
    #[serde(deserialize_with = "parse_now")]
    now: DateTime<FixedOffset>,
    window_days: u32,
    registry: Vec<Value>,
    channel: String,
}

fn parse_now<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<DateTime<FixedOffset>, D::Error> {
    DateTime::parse_from_rfc3339(&String::deserialize(d)?).map_err(serde::de::Error::custom)
}

impl KakaoBus {
    fn open(root: &Path) -> Result<Self> {
        if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(Isolation);
        }
        let root = root.canonicalize().map_err(|_| Isolation)?;
        if optional(&root.join(".achan-kakao"))?.as_deref() != Some(b"achan-kakao/v1\n") {
            return Err(Isolation);
        }
        let bytes = compare::read(&root.join("kakao.json"))?;
        let mut bus: Self = serde_json::from_slice(&bytes).map_err(|_| Invalid)?;
        if bus.schema != "achan-kakao/v1"
            || bus.now.offset().local_minus_utc() != 9 * 3600
            || !(1..=366).contains(&bus.window_days)
            || !bytes.trim_ascii_start().starts_with(b"{")
        {
            return Err(Invalid);
        }
        bus.root = root;
        Ok(bus)
    }

    fn workspace(&self) -> Result<Workspace> {
        let ws = Workspace::load(&self.root).map_err(|_| Invalid)?;
        if ws.root != self.root.join("inbox")
            || ws.state != ws.root.join("_state")
            || ws.receipts != ws.state.join("index.jsonl")
            || !ws.channels.contains_key(&self.channel)
            || !ws.collection_paths_available(
                &ws.state.join("kakao.json"),
                &ws.root.join("auto/kakao"),
            )
        {
            return Err(Isolation);
        }
        Ok(ws)
    }

    // Rescan the bounded window, including incomplete paths, on every pass.
    // A later file never consumes a missing predecessor's retry.
    fn scan(&self) -> Result<Scan> {
        let (health, rooms) = health::inspect(self)?;
        if health.rooms != "ok" {
            return Err(Unavailable);
        }
        let start = self
            .now
            .checked_sub_days(Days::new(self.window_days.into()))
            .ok_or(Invalid)?;
        let mut scan = Scan {
            first_day: start.date_naive(),
            last_day: self.now.date_naive(),
            ..Scan::default()
        };
        let mut budget = compare::LIMIT as usize;
        for room in rooms.iter().filter(|r| r["ambiguous"] != true) {
            let slug = room["slug"].as_str().ok_or(Invalid)?;
            scan.ids.insert(
                slug.to_owned(),
                room["chat_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(slug)
                    .to_owned(),
            );
            for day in entries(&self.root.join("bus/messages").join(slug))? {
                let Some(date) = day
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                else {
                    continue;
                };
                if !scan.in_window(date) {
                    continue;
                }
                for path in entries(&day)? {
                    if path.extension().is_none_or(|s| s != "json") {
                        continue;
                    }
                    let bytes = compare::read(&path)?;
                    budget = budget.checked_sub(bytes.len()).ok_or(Invalid)?;
                    let Some(msg) = message(&bytes, slug, room)? else {
                        scan.incomplete += 1;
                        continue;
                    };
                    if let Some(sent) = msg["sent_at"].as_str()
                        && DateTime::parse_from_rfc3339(sent).map_err(|_| Invalid)? < start
                    {
                        continue;
                    }
                    let handle = key(slug, msg["id"].as_str().ok_or(Invalid)?);
                    // The same envelope can appear in two day directories.
                    // Keep its newest directory independently of display time.
                    scan.days
                        .entry(handle.clone())
                        .and_modify(|d| *d = (*d).max(date))
                        .or_insert(date);
                    if let Some(old) = scan.messages.insert(handle, msg.clone())
                        && old != msg
                    {
                        return Err(Conflict);
                    }
                }
            }
        }
        scan.rooms = rooms;
        Ok(scan)
    }
}

fn message(bytes: &[u8], slug: &str, room: &Value) -> Result<Option<Value>> {
    let Ok(mut envelope) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(None);
    };
    if envelope["schema"] != "kakao-msg/v1"
        || !envelope["message"].is_object()
        || envelope.get("provider").is_some_and(|v| v != "kakao")
        || envelope.get("kind").is_some_and(|v| v != "message")
    {
        return Ok(None);
    }
    let mut msg = envelope["message"].take();
    if msg.get("room_slug").is_some_and(|s| s != slug)
        || msg.get("chat").is_some_and(|s| s != &room["name"])
    {
        return Err(Isolation);
    }
    if msg["id"].as_str().is_none_or(|id| id.trim().is_empty())
        || ["text", "sender", "reply_to"]
            .iter()
            .any(|k| msg.get(k).is_some_and(|v| !v.is_null() && !v.is_string()))
        || ["sent_at_estimated", "text_truncated", "is_me"]
            .iter()
            .any(|k| msg.get(k).is_some_and(|v| !v.is_boolean()))
        || ["sent_at", "captured_at"].iter().any(|k| {
            msg.get(k).is_some_and(|v| {
                !v.is_null()
                    && v.as_str()
                        .is_none_or(|s| DateTime::parse_from_rfc3339(s).is_err())
            })
        })
        || msg
            .get("attachments")
            .is_some_and(|v| !v.is_null() && !v.is_array())
    {
        return Ok(None);
    }
    msg["room_slug"] = slug.into();
    Ok(Some(msg))
}

#[derive(Default)]
struct Scan {
    first_day: NaiveDate,
    last_day: NaiveDate,
    days: BTreeMap<String, NaiveDate>,
    rooms: Vec<Value>,
    ids: BTreeMap<String, String>,
    messages: BTreeMap<String, Value>,
    incomplete: usize,
}

impl Scan {
    fn in_window(&self, date: NaiveDate) -> bool {
        (self.first_day..=self.last_day).contains(&date)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    cursor: Value,
    evidence: BTreeMap<String, Value>,
    // Preserve the checksum of earlier checkpoints until their first refresh.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    days: BTreeMap<String, String>,
    rooms: BTreeMap<String, String>,
    links: BTreeMap<String, String>,
    incomplete: usize,
    checksum: String,
}

impl Progress {
    fn load(path: &Path) -> Result<Self> {
        check_path(path).map_err(|_| Isolation)?;
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > compare::LIMIT)
        {
            return Err(CheckpointLimit);
        }
        let Some(bytes) = optional(path)? else {
            return Ok(Self::default());
        };
        let mut state: Self = serde_json::from_slice(&bytes).map_err(|_| Conflict)?;
        let checksum = std::mem::take(&mut state.checksum);
        if checksum != compare::digest(&state)
            || state.cursor["schema"] != "sync-cursor/v1"
            || state.cursor["provider"] != "kakao"
        {
            return Err(Conflict);
        }
        Ok(state)
    }

    fn reconcile(&mut self, scan: &Scan) -> Result<usize> {
        // Retain in-window conflict evidence across temporary sync gaps. An
        // old checkpoint has no day keys, so use its last scan as an upper
        // bound for one window. Never infer a day from sent_at or captured_at.
        if self.days.is_empty() && !self.evidence.is_empty() {
            let last =
                DateTime::parse_from_rfc3339(self.cursor["last_run_at"].as_str().ok_or(Conflict)?)
                    .map_err(|_| Conflict)?
                    .date_naive()
                    .to_string();
            self.days
                .extend(self.evidence.keys().map(|id| (id.clone(), last.clone())));
        }
        self.days
            .retain(|_, day| day.parse().is_ok_and(|d| scan.in_window(d)));
        self.evidence.retain(|id, _| self.days.contains_key(id));
        self.links.retain(|id, _| self.days.contains_key(id));
        let previous = self.evidence.len();
        self.days.extend(
            scan.days
                .iter()
                .map(|(key, day)| (key.clone(), day.to_string())),
        );
        for (slug, id) in &scan.ids {
            if self
                .rooms
                .insert(slug.clone(), id.clone())
                .is_some_and(|old| old != *id)
            {
                return Err(Conflict);
            }
        }
        if self.rooms.values().collect::<BTreeSet<_>>().len() != self.rooms.len() {
            return Err(Conflict);
        }
        for (handle, msg) in &scan.messages {
            if self
                .evidence
                .insert(handle.clone(), msg.clone())
                .is_some_and(|old| old != *msg)
            {
                return Err(Conflict);
            }
        }
        self.incomplete = scan.incomplete;
        Ok(self.evidence.len() - previous)
    }
}

#[derive(Default, Serialize)]
pub struct Summary {
    messages: usize,
    added: usize,
    incomplete: usize,
}

pub fn health(root: &Path) -> Result<Health> {
    Ok(health::inspect(&KakaoBus::open(root)?)?.0)
}

pub fn collect(root: &Path, compare: bool) -> Result<Summary> {
    transaction(root, compare, || Ok(()))
}

fn transaction(
    root: &Path,
    compare_only: bool,
    before_cursor: impl FnOnce() -> Result<()>,
) -> Result<Summary> {
    let bus = KakaoBus::open(root)?;
    let scan = bus.scan()?;
    let ws = bus.workspace()?;
    let _lock = if compare_only {
        None
    } else {
        Some(ws.lock().map_err(|_| Storage)?)
    };
    let file = ws.state.join("kakao.json");
    let mut state = if compare_only {
        Progress::default()
    } else {
        Progress::load(&file)?
    };
    let now = bus.now.to_rfc3339_opts(SecondsFormat::Secs, false);
    if state.cursor["last_run_at"]
        .as_str()
        .is_some_and(|prev| prev > now.as_str())
    {
        return Err(Stale);
    }
    let added = if compare_only {
        0
    } else {
        state.reconcile(&scan)?
    };
    // Both commands project this scan alone. Retained rows can block a
    // conflicting replay but cannot invent a message on a partial bus.
    let mut envelopes = Vec::new();
    for msg in scan.messages.values() {
        let mut row = msg.clone();
        row.as_object_mut().ok_or(Invalid)?.retain(|k, _| {
            matches!(
                k.as_str(),
                "room_slug"
                    | "id"
                    | "sender"
                    | "reply_to"
                    | "text"
                    | "sent_at"
                    | "captured_at"
                    | "is_me"
                    | "attachments"
            )
        });
        envelopes.push(json!({"schema":"kakao-msg/v1","message":row}));
    }
    let page = serde_json::from_value(json!({"schema":"achan-compare-page/v1","provider":"kakao",
        "scope":"fixture","now":now,"window_days":bus.window_days,"registry":bus.registry,
        "rooms":scan.rooms,"envelopes":envelopes}))
    .map_err(|_| Invalid)?;
    let reference = if compare_only {
        let bytes = compare::read(&bus.root.join("kakao.reference.json"))?;
        Some(serde_json::from_slice(&bytes).map_err(|_| Invalid)?)
    } else {
        None
    };
    let result = compare::normalize(&page, reference.as_ref())?;
    if !compare_only {
        state.cursor = result.cursor;
        state.checksum = compare::digest(&state);
        // Detect capacity refusal before changing either published file.
        let bytes = serde_json::to_vec(&state).map_err(|_| Storage)?;
        if bytes.len() as u64 > compare::LIMIT {
            return Err(CheckpointLimit);
        }
        let dir = ws.root.join("auto/kakao");
        check_path(&dir).map_err(|_| Isolation)?;
        create_dir(&dir).map_err(|_| Storage)?;
        compare::publish(&dir.join("_index.json"), &result.index, || Ok(()))?;
        before_cursor()?;
        compare::publish_bytes(&file, &bytes, || Ok(()))?;
    }
    Ok(Summary {
        messages: result.index["message_count"].as_u64().ok_or(Invalid)? as usize,
        added,
        incomplete: scan.incomplete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kakao_interruption_publishes_index_before_cursor_and_resumes() {
        let copy = tempfile::tempdir().unwrap();
        let root = copy.path();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        fs::copy(
            fixtures.join("workspace.config.yaml"),
            root.join("workspace.config.yaml"),
        )
        .unwrap();
        fs::write(root.join(".achan-kakao"), "achan-kakao/v1\n").unwrap();
        let first = "bus/messages/alpha/2026-01-10/114000-2a53a97b.json";
        let later = "bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json";
        let put = |file: &str| {
            let dest = root.join(file);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            fs::copy(fixtures.join("io/kakao").join(file), dest).unwrap();
        };
        for file in ["kakao.json", "bus/rooms/rooms.json", first] {
            put(file)
        }
        assert_eq!(collect(root, false).unwrap().added, 1);
        let file = root.join("inbox/_state/kakao.json");
        let before = fs::read(&file).unwrap();
        put(later);
        let interrupted = transaction(root, false, || {
            let index: Value = serde_json::from_slice(
                &fs::read(root.join("inbox/auto/kakao/_index.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(index["message_count"], 2);
            Err(Storage)
        });
        assert!(matches!(interrupted, Err(Storage)));
        assert_eq!(fs::read(file).unwrap(), before);
        assert_eq!(collect(root, false).unwrap().added, 1);
        assert_eq!(collect(root, false).unwrap().added, 0);
    }
}
