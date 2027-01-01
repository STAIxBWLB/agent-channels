//! One-shot synthetic bus consumer. All inputs have fixed roots in a marked
//! copy. The registry cannot supply a relay path, queue or executable.
mod captures;
mod health;

use super::{State, compare};
use crate::{
    Outcome, Workspace,
    import::{Bundle, Origin, Primary, create_dir},
    workspace::check_path,
};
use captures::Captures;
use chrono::{DateTime, Days, FixedOffset, NaiveDate, SecondsFormat};
pub use health::Health;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
    ExportScanIncomplete,
    Conflict,
    Mismatch,
    Stale,
    CheckpointLimit,
    Storage,
    CollectionRequired,
    SourceChanged,
    AmbiguousIdentity,
    InvalidInput,
    InvalidChannel,
    InvalidManifest,
    InvalidReceipt,
    InvalidCursor,
    MissingReceipt,
    MissingManifest,
    InvalidConfig,
    #[serde(untagged)]
    Provider(State),
}
type Result<T> = std::result::Result<T, Error>;
use Error::*;

impl From<crate::Error> for Error {
    fn from(error: crate::Error) -> Self {
        use crate::Error as Intake;
        match error {
            Intake::Config
            | Intake::MissingWorkspaceConfig
            | Intake::NonAsciiPath(_)
            | Intake::DropPath { .. } => InvalidConfig,
            Intake::Io | Intake::DropPathIo { .. } => Storage,
            Intake::Input => InvalidInput,
            Intake::Channel => InvalidChannel,
            Intake::Manifest | Intake::Terminal { .. } => InvalidManifest,
            Intake::Receipt => InvalidReceipt,
            Intake::Cursor => InvalidCursor,
            Intake::MissingReceipt => MissingReceipt,
            Intake::MissingManifest => MissingManifest,
            Intake::AmbiguousIdentity => AmbiguousIdentity,
            Intake::SourceChanged => SourceChanged,
            Intake::Conflict => Conflict,
        }
    }
}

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

const SCAN_LIMIT: usize = 32 * 1024 * 1024;

enum Asset {
    Bytes(Vec<u8>),
    Missing,
    Oversized,
    OverBudget,
}

// Only attachments and exports can be held independently. A bad manifest,
// checkpoint or message must still stop collection. Reserve no budget for a
// skipped file so that later, smaller candidates can still be verified.
fn asset(file: &Path, declared: Option<u64>, remaining: &mut usize) -> Result<Asset> {
    check_path(file).map_err(|_| Isolation)?;
    let meta = match file.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Asset::Missing),
        Err(_) => return Err(Storage),
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Err(Isolation),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(Isolation);
        }
    }
    if meta.len() > compare::LIMIT || declared.is_some_and(|size| size > compare::LIMIT) {
        return Ok(Asset::Oversized);
    }
    if meta.len() > *remaining as u64 {
        return Ok(Asset::OverBudget);
    }
    // The local copy may have changed since the metadata check. Keep the
    // bounded reader's link and inode checks and charge the actual length.
    let bytes = match compare::read(file) {
        Err(compare::Failure::InvalidPage) => return Ok(Asset::Oversized),
        result => result?,
    };
    let Some(left) = remaining.checked_sub(bytes.len()) else {
        return Ok(Asset::OverBudget);
    };
    *remaining = left;
    Ok(Asset::Bytes(bytes))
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

fn key(slug: &str, day: NaiveDate, id: &str) -> String {
    // The relay's opaque ID can recur on a later day. Use the directory,
    // never a display or estimated timestamp, to disambiguate occurrences.
    compare::digest(("kakao", "fixture", slug, day.to_string(), id))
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
        let ws = Workspace::load(&self.root).map_err(Error::from)?;
        if ws.root != self.root.join("inbox")
            || ws.state != ws.root.join("_state")
            || ws.receipts != ws.state.join("index.jsonl")
            || !ws.collection_paths_available(
                &ws.state.join("kakao.json"),
                &ws.root.join("auto/kakao"),
            )
        {
            return Err(Isolation);
        }
        if !ws.channels.contains_key(&self.channel) {
            return Err(InvalidChannel);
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
                    let handle = key(slug, date, msg["id"].as_str().ok_or(Invalid)?);
                    scan.days.insert(handle.clone(), date);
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

    fn retain_window(&mut self, scan: &Scan) -> Result<()> {
        // Rekey earlier checkpoints only after verifying their checksum.
        // For undated legacy rows prefer the exact envelope's directory.
        // A partial bus leaves the last scan as a conservative upper bound.
        let mut days = std::mem::take(&mut self.days);
        let mut links = std::mem::take(&mut self.links);
        if days.is_empty() && !self.evidence.is_empty() {
            for (handle, msg) in &scan.messages {
                let old = compare::identity(
                    "fixture",
                    msg["room_slug"].as_str().ok_or(Conflict)?,
                    msg["id"].as_str().ok_or(Conflict)?,
                );
                if self.evidence.get(&old) == Some(msg) {
                    days.insert(old, scan.days[handle].to_string());
                }
            }
        }
        for (old, msg) in std::mem::take(&mut self.evidence) {
            let slug = msg["room_slug"].as_str().ok_or(Conflict)?;
            let id = msg["id"].as_str().ok_or(Conflict)?;
            let date = match days.remove(&old) {
                Some(day) => day.parse().map_err(|_| Conflict)?,
                None => DateTime::parse_from_rfc3339(
                    self.cursor["last_run_at"].as_str().ok_or(Conflict)?,
                )
                .map_err(|_| Conflict)?
                .date_naive(),
            };
            if !scan.in_window(date) {
                continue;
            }
            let handle = key(slug, date, id);
            if old != handle && old != compare::identity("fixture", slug, id) {
                return Err(Conflict);
            }
            if let Some(link) = links.remove(&old) {
                self.links.insert(handle.clone(), link);
            }
            self.days.insert(handle.clone(), date.to_string());
            if self.evidence.insert(handle, msg).is_some() {
                return Err(Conflict);
            }
        }
        Ok(())
    }

    // Collection can establish a binding or replace a slug fallback with
    // a native ID. Staging must wait for that binding to be committed.
    fn room_needs_collection(&self, slug: &str, current: &str) -> Result<bool> {
        match self.rooms.get(slug).map(String::as_str) {
            Some(saved) if saved == current => Ok(false),
            Some(saved) if saved != slug => Err(Conflict),
            _ => Ok(true),
        }
    }

    fn reconcile(&mut self, scan: &Scan) -> Result<usize> {
        self.retain_window(scan)?;
        let previous = self.evidence.len();
        self.days.extend(
            scan.days
                .iter()
                .map(|(key, day)| (key.clone(), day.to_string())),
        );
        // Room selection expires independently of in-window conflict evidence.
        self.rooms.retain(|slug, _| scan.ids.contains_key(slug));
        for (slug, id) in &scan.ids {
            if self.room_needs_collection(slug, id)? {
                self.rooms.insert(slug.clone(), id.clone());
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
    captures: Captures,
    exports_held: usize,
    selections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'static str>,
}

pub fn health(root: &Path) -> Result<Health> {
    let bus = KakaoBus::open(root)?;
    bus.workspace()?;
    Ok(health::inspect(&bus)?.0)
}

fn require_replay(root: &Path) -> Result<()> {
    let state = Workspace::io_registry(root)
        .map_err(|_| InvalidConfig)?
        .replay_state();
    if state != State::Ready {
        return Err(Provider(state));
    }
    Ok(())
}

pub fn collect(root: &Path, compare: bool) -> Result<Summary> {
    transaction(root, compare, KakaoBus::scan, || Ok(()))
}

fn transaction(
    root: &Path,
    compare_only: bool,
    read: impl FnOnce(&KakaoBus) -> Result<Scan>,
    before_cursor: impl FnOnce() -> Result<()>,
) -> Result<Summary> {
    let _lock = if compare_only {
        None
    } else {
        require_replay(root)?;
        let bus = KakaoBus::open(root)?;
        let ws = bus.workspace()?;
        // A first lock creates the inbox. Validate an uninitialized copy
        // without side effects, discarding all preflight data.
        if !ws
            .state
            .join("achan.lock")
            .try_exists()
            .map_err(|_| Storage)?
        {
            eligible(&bus, &bus.scan()?, &BTreeMap::new())?;
        }
        Some(ws.lock().map_err(|_| Storage)?)
    };
    // Writer invariant: reload the decision, marker, clock and inputs after
    // acquiring the pinned workspace lock. Only this scan can be published,
    // and the guard lives through both renames. Compare is read-only.
    if !compare_only {
        require_replay(root)?;
    }
    let bus = KakaoBus::open(root)?;
    let ws = bus.workspace()?;
    let scan = read(&bus)?;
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
    let (captures, selections) = eligible(&bus, &scan, &state.evidence)?;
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
    let result = compare::normalize(page, scan.messages.keys().cloned(), reference.as_ref())?;
    if !compare_only {
        for (handle, bytes) in &captures.files {
            let hash = format!("{:x}", Sha256::digest(bytes));
            if state
                .links
                .insert(handle.clone(), hash.clone())
                .is_some_and(|old| old != hash)
            {
                return Err(Conflict);
            }
        }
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
        captures,
        exports_held: 0,
        selections,
        outcome: None,
    })
}

fn eligible(
    bus: &KakaoBus,
    scan: &Scan,
    retained: &BTreeMap<String, Value>,
) -> Result<(Captures, Vec<String>)> {
    let captures = captures::reconcile(&bus.root, &scan.messages, retained)?;
    let selections = scan
        .messages
        .iter()
        .filter(|(k, msg)| {
            msg["attachments"].as_array().is_none_or(Vec::is_empty)
                || (msg["attachments"].as_array().is_some_and(|a| a.len() == 1)
                    && captures.files.contains_key(*k))
        })
        .map(|(k, _)| k.clone())
        .collect();
    Ok((captures, selections))
}

fn manual(bus: &KakaoBus, wanted: Option<&str>) -> Result<(Summary, Option<Vec<u8>>)> {
    let mut handles = BTreeSet::new();
    let mut found = None;
    let mut budget = SCAN_LIMIT;
    let mut summary = Summary::default();
    for file in entries(&bus.root.join("exports"))? {
        if file.extension().is_none_or(|s| s != "txt") {
            continue;
        }
        let Asset::Bytes(bytes) = asset(&file, None, &mut budget)? else {
            summary.exports_held += 1;
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        let id = format!("export-{:x}", Sha256::digest(&bytes));
        if wanted == Some(&id) {
            found = Some(bytes)
        }
        handles.insert(id);
    }
    // Skipped bytes have no verified digest. A miss in a partial scan
    // cannot establish which file, if any, matches the requested handle.
    if wanted.is_some() && found.is_none() && summary.exports_held > 0 {
        return Err(ExportScanIncomplete);
    }
    summary.selections = handles.into_iter().collect();
    Ok((summary, found))
}

pub fn exports(root: &Path) -> Result<Summary> {
    Ok(manual(&KakaoBus::open(root)?, None)?.0)
}

#[derive(PartialEq)]
struct Selection {
    name: &'static str,
    bytes: Vec<u8>,
    attachment: Option<Vec<u8>>,
}

// Run once before creating the lock and again inside the import transaction.
// A current candidate is not evidence that a prior collection committed it.
fn selected(bus: &KakaoBus, ws: &Workspace, handle: &str) -> Result<Selection> {
    if handle.starts_with("export-") {
        return Ok(Selection {
            name: "export.txt",
            bytes: manual(bus, Some(handle))?.1.ok_or(Unavailable)?,
            attachment: None,
        });
    }
    let scan = bus.scan()?;
    let mut state = Progress::load(&ws.state.join("kakao.json"))?;
    state.retain_window(&scan)?;
    let (mut captures, handles) = eligible(bus, &scan, &state.evidence)?;
    if !handles.iter().any(|h| h == handle) {
        return Err(Unavailable);
    }
    let msg = &scan.messages[handle];
    let slug = msg["room_slug"].as_str().ok_or(Invalid)?;
    let saved = state.evidence.get(handle).ok_or(CollectionRequired)?;
    if saved != msg {
        return Err(Conflict);
    }
    let needs_collection =
        state.room_needs_collection(slug, scan.ids.get(slug).ok_or(Conflict)?)?;
    let attachment = captures.files.remove(handle);
    if let Some(file) = &attachment {
        let digest = state.links.get(handle).ok_or(CollectionRequired)?;
        if digest != &format!("{:x}", Sha256::digest(file)) {
            return Err(Conflict);
        }
    }
    if needs_collection {
        return Err(CollectionRequired);
    }
    let envelope =
        json!({"schema":"kakao-msg/v1","provider":"kakao","kind":"message","message":msg});
    Ok(Selection {
        name: "message.json",
        bytes: serde_json::to_vec(&envelope).map_err(|_| Invalid)?,
        attachment,
    })
}

pub fn stage(root: &Path, selection: &str) -> Result<Summary> {
    stage_checked(root, selection, || {})
}

fn stage_checked(root: &Path, selection: &str, on_locked: impl FnOnce()) -> Result<Summary> {
    let bus = KakaoBus::open(root)?;
    require_replay(root)?;
    let ws = bus.workspace()?;
    let original = selected(&bus, &ws, selection)?;
    let input = Bundle {
        origin: Origin::Replay,
        primary: Primary::Recorded {
            name: original.name,
            bytes: &original.bytes,
        },
        channel: &bus.channel,
        provider_id: (!selection.starts_with("export-")).then_some(selection),
        mail: None,
    };
    let recheck = || -> Result<()> {
        on_locked();
        require_replay(root)?;
        let current = KakaoBus::open(root)?;
        if current.channel != bus.channel || current.root != bus.root {
            return Err(SourceChanged);
        }
        let fresh = current.workspace()?;
        let config = &ws.channels[&bus.channel];
        let updated = &fresh.channels[&current.channel];
        if fresh.pending != ws.pending
            || fresh.raw != ws.raw
            || fresh.manifest != ws.manifest
            || fresh.template != ws.template
            || updated.provider != config.provider
            || updated.kind != config.kind
        {
            return Err(SourceChanged);
        }
        match selected(&current, &fresh, selection) {
            Ok(value) if value == original => Ok(()),
            Ok(_) => Err(SourceChanged),
            // Preflight proved this digest was available. A separate hold
            // cannot explain away the loss of a previously verified selection.
            Err(Unavailable | ExportScanIncomplete) if selection.starts_with("export-") => {
                Err(SourceChanged)
            }
            Err(reason) => Err(reason),
        }
    };
    // Preserve the domain error across the shared intake callback, including
    // a permission revocation while waiting for the lock.
    let mut refusal = None;
    let outcome = ws
        .import_bundle(input, original.attachment.as_deref(), || {
            recheck().map_err(|reason| {
                refusal = Some(reason);
                crate::Error::SourceChanged
            })
        })
        .map_err(|err| refusal.unwrap_or_else(|| err.into()))?;
    Ok(Summary {
        outcome: Some(if outcome == Outcome::Duplicate {
            "replayed"
        } else {
            "staged"
        }),
        ..Summary::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kakao_prior_checkpoint_upgrades_without_recounting_or_losing_a_conflict() {
        let date = NaiveDate::from_ymd_opt(2026, 1, 9).unwrap();
        let msg = json!({"room_slug":"alpha","id":"opaque","sent_at":null,"text":"before"});
        let old = compare::identity("fixture", "alpha", "opaque");
        let handle = key("alpha", date, "opaque");
        let mut scan = Scan {
            first_day: date,
            last_day: date.succ_opt().unwrap(),
            days: BTreeMap::from([(handle.clone(), date)]),
            messages: BTreeMap::from([(handle.clone(), msg.clone())]),
            ..Scan::default()
        };
        for dated in [false, true] {
            let mut state = Progress {
                cursor: json!({"schema":"sync-cursor/v1","provider":"kakao","last_run_at":"2026-01-10T12:00:00+09:00"}),
                evidence: BTreeMap::from([(old.clone(), msg.clone())]),
                links: BTreeMap::from([(old.clone(), "link".to_owned())]),
                ..Progress::default()
            };
            if dated {
                state.days.insert(old.clone(), date.to_string());
            }
            state.checksum = compare::digest(&state);
            let dir = crate::linkless_tempdir();
            let file = dir.path().join("checkpoint");
            fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
            let mut restored = Progress::load(&file).unwrap();
            assert_eq!(restored.reconcile(&scan), Ok(0));
            assert_eq!(restored.evidence, scan.messages);
            assert_eq!(restored.links[&handle], "link");
            scan.messages.get_mut(&handle).unwrap()["text"] = json!("changed");
            assert_eq!(restored.reconcile(&scan), Err(Conflict));
            scan.messages.insert(handle.clone(), msg.clone());
        }
    }

    const RELAY_MESSAGE: &str = "bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json";

    fn replay_fixture() -> (tempfile::TempDir, PathBuf) {
        let copy = crate::linkless_tempdir();
        let root = copy.path();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/io/kakao");
        fs::write(root.join(".achan-kakao"), "achan-kakao/v1\n").unwrap();
        for file in [
            "workspace.config.yaml",
            "kakao.json",
            "bus/rooms/rooms.json",
            RELAY_MESSAGE,
            "exports/manual.txt",
        ] {
            let dest = root.join(file);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            fs::copy(fixtures.join(file), dest).unwrap();
        }
        (copy, fixtures)
    }

    #[test]
    fn replay_origin_covers_relay_and_export() {
        let (copy, _) = replay_fixture();
        let root = copy.path();
        let export = exports(root).unwrap().selections.remove(0);
        assert_eq!(stage(root, &export).unwrap().outcome, Some("staged"));
        let ws = Workspace::load(root).unwrap();
        let (receipts, _, staged) = ws.read(true).unwrap();
        assert_eq!(receipts.rows()[0]["source"], "drop");
        assert_eq!(staged[0].data()["metadata"]["origin"], "replay");
        // Re-import the same bytes as a drop, then simulate a lost receipt.
        let path = ws.pending.join(staged[0].field("id")).join(&ws.manifest);
        let before = staged[0].as_bytes();
        let file = root.join("exports/manual.txt");
        let drop = || crate::Drop {
            file: &file,
            channel: "incoming",
            provider_id: None,
        };
        assert_eq!(ws.import(drop()), Ok(Outcome::Duplicate));
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_file(&ws.receipts).unwrap();
        assert_eq!(ws.import(drop()), Ok(Outcome::Recovered));
        assert_eq!(fs::read(&path).unwrap(), before);

        let message = collect(root, false).unwrap().selections.remove(0);
        assert_eq!(stage(root, &message).unwrap().outcome, Some("staged"));
        let (ledger, _, items) = ws.read(true).unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            assert_eq!(item.data()["metadata"]["origin"], "replay");
        }
        assert_eq!(ledger.rows().len(), 2);
        assert!(ledger.rows().iter().all(|row| row["source"] == "drop"));
    }

    #[test]
    fn kakao_stage_rechecks_both_selections_under_lock_without_plaintext_scratch() {
        let (copy, fixtures) = replay_fixture();
        let root = copy.path();
        let message = collect(root, false).unwrap().selections.remove(0);
        let export = exports(root).unwrap().selections.remove(0);
        let state = root.join("inbox/_state");
        let config = root.join("workspace.config.yaml");
        let enabled = fs::read_to_string(&config).unwrap();
        let disabled = enabled.replace("enabled: true", "enabled: false");
        let tree = || (entries(root).unwrap(), entries(&state).unwrap());
        let before = tree();
        for handle in [&message, &export] {
            let result = stage_checked(root, handle, || {
                let lock = fs::File::open(state.join("achan.lock")).unwrap();
                assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                assert_eq!(tree(), before);
                fs::write(&config, &disabled).unwrap();
            });
            assert!(matches!(result, Err(Provider(State::Disabled))));
            assert_eq!(tree(), before);
            fs::write(&config, &enabled).unwrap();
        }
        let checkpoint = fs::read(state.join("kakao.json")).unwrap();
        let result = stage_checked(root, &message, || {
            let file = root.join(RELAY_MESSAGE);
            let mut row: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            row["message"]["text"] = json!("changed while waiting");
            fs::write(file, row.to_string()).unwrap();
        });
        assert!(matches!(result, Err(Conflict)));
        assert_eq!(fs::read(state.join("kakao.json")).unwrap(), checkpoint);
        assert_eq!(tree(), before);
        let result = stage_checked(root, &export, || {
            fs::write(root.join("exports/manual.txt"), "changed").unwrap();
        });
        assert!(matches!(result, Err(SourceChanged)));
        let file = root.join("exports/manual.txt");
        let unrelated = root.join("exports/unrelated.txt");
        fs::File::create(&unrelated)
            .unwrap()
            .set_len(compare::LIMIT + 1)
            .unwrap();
        for remove in [false, true] {
            fs::copy(fixtures.join("exports/manual.txt"), &file).unwrap();
            let result = stage_checked(root, &export, || {
                if remove {
                    fs::remove_file(&file).unwrap();
                } else {
                    fs::write(&file, b"changed").unwrap();
                }
            });
            assert!(matches!(result, Err(SourceChanged)));
            assert_eq!(tree(), before);
        }
        fs::remove_file(unrelated).unwrap();
        fs::copy(fixtures.join("exports/manual.txt"), &file).unwrap();
        let result = stage_checked(root, &export, || {
            fs::File::create(file)
                .unwrap()
                .set_len(compare::LIMIT + 1)
                .unwrap();
        });
        assert!(matches!(result, Err(SourceChanged)));
        assert_eq!(tree(), before);
        assert!(!root.join("inbox/items").exists());
        assert!(!state.join("index.jsonl").exists());
    }

    #[test]
    fn kakao_interruption_publishes_index_before_cursor_and_resumes() {
        let copy = crate::linkless_tempdir();
        let root = copy.path();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        fs::copy(
            fixtures.join("io/kakao/workspace.config.yaml"),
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
        let scan_locked = |bus: &KakaoBus| {
            let lock = fs::File::open(root.join("inbox/_state/achan.lock")).unwrap();
            assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
            put(later);
            bus.scan()
        };
        let interrupted = transaction(root, false, scan_locked, || {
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
