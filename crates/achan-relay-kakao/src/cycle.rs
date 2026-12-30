//! Explicit, bounded replay. A tick carries a clock independent of the
//! driver's observation. The session lock covers the complete input stream.
use crate::{
    Clock, Driver, Error, FakeDriver, Observation, RelayState, Result, Session, Target,
    driver::MAX_AGE_MS,
    files::{self, Capture, Limits},
    messages::{self, Row},
    schedule::{Claims, Schedule},
    session::Opened,
    storage::{Object, digest, empty, encode, fetch},
};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::{Path, PathBuf},
};

#[cfg(any(test, feature = "live"))]
#[path = "live.rs"]
pub(crate) mod live;
#[cfg(all(feature = "live", not(test)))]
pub use live::run as run_live;
#[path = "operator.rs"]
mod operator;
#[path = "queue.rs"]
pub(crate) mod queue;
#[path = "rollback.rs"]
pub(crate) mod rollback;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayAction {
    Doctor,
    Status,
    Once,
    Run,
    Pause,
    Resume,
    Panel(u16),
}

/// What `pause` and `resume` leave for the process that holds a live root.
const REQUEST: &str = "control.json";
/// A request while it is applied. A newer one can then arrive next to it.
const TAKEN: &str = "control.taken";

/// A pause or a resume for that process.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    paused: bool,
}

/// The setting that a request asks for. A file that is too large to be one
/// cannot be read either.
fn request(dir: &File, name: &str) -> Result<Option<bool>> {
    let bytes = match fetch(dir, name.as_ref()) {
        Err(Error::Invalid) => return Err(Error::Request),
        bytes => bytes?,
    };
    let read = |bytes: Vec<u8>| serde_json::from_slice::<Object<Request>>(&bytes);
    bytes
        .map(|bytes| read(bytes).map(|request| request.0.paused))
        .transpose()
        .map_err(|_| Error::Request)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub state: String,
    pub ready: bool,
    pub paused: bool,
    pub send_enabled: bool,
    pub heartbeat_at: String,
    pub last_cycle_finished: Option<String>,
    pub cycles: u64,
    pub messages: u64,
    pub content_differences: u64,
    pub failed_rooms: usize,
    pub truncated: usize,
    pub schedule_due: bool,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pending_files: usize,
}

#[derive(Serialize, Deserialize)]
struct Room {
    #[serde(flatten, skip_serializing)]
    _extra: BTreeMap<String, serde::de::IgnoredAny>,
    name: String,
    chat_id: String,
    slug: String,
    managed: bool,
    send_allowed: bool,
    priority: String,
    /// The owner agreed that a live cycle opens this room, which can mark its
    /// messages as read. It is written nowhere, so a changed answer keeps the
    /// saved state.
    #[serde(default, skip_serializing)]
    #[cfg_attr(not(any(test, feature = "live")), allow(dead_code))]
    read_allowed: bool,
}

#[derive(Deserialize)]
struct Runtime {
    #[serde(flatten)]
    _extra: BTreeMap<String, serde::de::IgnoredAny>,
    file_limits: Option<Limits>,
    schema: String,
    rooms: Vec<Room>,
    schedule: Schedule,
    #[serde(default, deserialize_with = "present")]
    ticks: Option<Vec<Tick>>,
    /// Reads the real app instead of a recording. A setting that this build
    /// does not know is refused.
    #[serde(default, deserialize_with = "present")]
    live: Option<Object<Live>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Live {
    /// A root can be paused, imported and inspected without a helper. Only a
    /// cycle needs one.
    #[serde(default, deserialize_with = "present")]
    helper: Option<Object<Pin>>,
}

/// The one helper that the caller trusts. No part has a default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub path: PathBuf,
    pub sha256: String,
    pub version: String,
    /// The code requirement that the system checks the signature against.
    pub requirement: String,
}

impl Pin {
    /// The form alone. It does not look at the file.
    pub(crate) fn formed(&self) -> bool {
        let text = |value: &str| !value.trim().is_empty() && !value.contains(char::is_control);
        self.path.is_absolute()
            && self.path.to_str().is_some_and(text)
            && files::valid_hash(&self.sha256)
            && text(&self.version)
            && text(&self.requirement)
    }
}

/// A key with `null` is present, so it cannot hide a mixture.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tick {
    at_ms: u64,
    #[serde(default)]
    checks_ms: Vec<u64>,
    scans: Vec<Scan>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scan {
    slug: String,
    window_id: u64,
    scan_id: u64,
    observation: Value,
    rows: Vec<Row>,
    #[serde(default)]
    files: Vec<Capture>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

pub(crate) fn time(ms: u64) -> Result<String> {
    // Formatting would panic on a time that the offset moves out of range.
    crate::schedule::kst(ms)?;
    let utc = DateTime::from_timestamp_millis(ms.try_into().map_err(|_| Error::Clock)?)
        .filter(|t| t.timestamp() > 0)
        .ok_or(Error::Clock)?;
    Ok(utc
        .with_timezone(&FixedOffset::east_opt(9 * 3600).unwrap())
        .to_rfc3339_opts(SecondsFormat::Secs, false))
}

impl Runtime {
    fn key(&self) -> Result<String> {
        match &self.file_limits {
            Some(limits) => digest(&(&self.rooms, &self.schedule, limits)),
            None => digest(&(&self.rooms, &self.schedule)),
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// The recording. A live root has none, so nothing can replay it.
    fn ticks(&self) -> Result<&[Tick]> {
        self.ticks.as_deref().ok_or(Error::Recording)
    }

    fn managed_rooms(&self) -> Vec<&Room> {
        let mut rooms: Vec<_> = self.rooms.iter().filter(|r| r.managed).collect();
        rooms.sort_by_key(|room| match room.priority.as_str() {
            "high" => 0,
            "medium" => 1,
            _ => 2,
        });
        rooms
    }

    /// The managed rooms as a live cycle opens them. A batch that was full
    /// goes on where it stopped. Otherwise busy first rooms could keep the
    /// last ones waiting for ever.
    fn rooms_from(&self, resume: Option<&str>) -> Vec<&Room> {
        let mut rooms = self.managed_rooms();
        let first = rooms.iter().position(|r| Some(&*r.slug) == resume);
        rooms.rotate_left(first.unwrap_or(0));
        rooms
    }

    /// The one loader. It only sees bytes, so every caller decides which open
    /// directory they come from.
    fn parse(bytes: Option<Vec<u8>>) -> Result<Self> {
        let bytes = bytes.ok_or(Error::Recording)?;
        let config: Self = serde_json::from_slice(&bytes).map_err(|_| Error::Recording)?;
        // Version 1 only has a recording. Version 2 has exactly one form.
        let form = match (config.schema.as_str(), &config.ticks, &config.live) {
            ("achan-relay-runtime/v1" | "achan-relay-runtime/v2", Some(ticks), None) => {
                (1..=512).contains(&ticks.len())
            }
            ("achan-relay-runtime/v2", None, Some(live)) => {
                live.0.helper.as_ref().is_none_or(|pin| pin.0.formed())
            }
            _ => false,
        };
        if !bytes.trim_ascii_start().starts_with(b"{")
            || !form
            || !(1..=32).contains(&config.rooms.len())
        {
            return Err(Error::Recording);
        }
        config.schedule.validate()?;
        if let Some(limits) = &config.file_limits {
            limits.validate()?;
        }
        let (mut names, mut ids, mut slugs) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for r in &config.rooms {
            if [&r.name, &r.chat_id, &r.slug]
                .iter()
                .any(|s| s.is_empty() || s.trim() != s.as_str() || s.chars().any(char::is_control))
                || r.name.len() > 256
                || r.chat_id.len() > 128
                || !crate::bus::valid_slug(&r.slug)
                || !matches!(r.priority.as_str(), "high" | "medium" | "low")
                || !names.insert(&r.name)
                || !ids.insert(&r.chat_id)
                || !slugs.insert(&r.slug)
            {
                return Err(Error::Registry);
            }
        }
        if !config.rooms.iter().any(|r| r.managed) {
            return Err(Error::Registry);
        }
        let mut previous = 0;
        for tick in config.ticks.iter().flatten() {
            if tick.at_ms <= previous {
                return Err(Error::Clock);
            }
            time(tick.at_ms)?;
            previous = tick.at_ms;
            if tick.checks_ms.len() > 16384 || tick.scans.len() > config.rooms.len() {
                return Err(Error::Recording);
            }
            let mut selected = BTreeSet::new();
            for scan in &tick.scans {
                if !config.rooms.iter().any(|r| r.slug == scan.slug)
                    || !selected.insert(&scan.slug)
                    || scan.rows.len() > 1024
                {
                    return Err(Error::Registry);
                }
            }
        }
        Ok(config)
    }
}

// Subsequent sampling consumes the recorded readings in order. Once the
// stream ends, the deterministic clock stays at its last reading.
impl Tick {
    fn clock(&self) -> impl Clock + '_ {
        let mut samples = self.checks_ms.iter().copied();
        let mut current = self.at_ms;
        move || {
            if let Some(ms) = samples.next() {
                if ms < current {
                    return Err(Error::Clock);
                }
                current = ms;
            }
            Ok(current)
        }
    }
    /// A manual tick can leave rooms out. A scheduled one cannot.
    fn observed(&self, manual: bool) -> impl Fn(&str) -> bool + '_ {
        move |slug| !manual || self.scans.iter().any(|scan| scan.slug == slug)
    }
    fn scan(&self, room: &Room) -> Result<&Scan> {
        self.scans
            .iter()
            .find(|s| s.slug == room.slug)
            .ok_or(Error::Driver)
    }
}

struct Frames<'a>(&'a Runtime, &'a Tick);

impl Driver for Frames<'_> {
    fn observe(&mut self, target: &Target) -> Result<Observation> {
        let room = self
            .0
            .rooms
            .iter()
            .find(|r| r.chat_id == target.id && r.managed)
            .ok_or(Error::Registry)?;
        let scan = self.1.scan(room)?;
        FakeDriver::from_json(&encode(&scan.observation)?)?.observe_checked(target)
    }
}

struct Selection(Vec<(Target, Observation)>);

impl Selection {
    fn check(&self, clock: &mut impl Clock) -> Result<()> {
        let now = clock.now_ms()?;
        for (target, observation) in &self.0 {
            observation.verify_at(target, now)?;
        }
        Ok(())
    }
}

fn preflight(
    config: &Runtime,
    tick: &Tick,
    clock: &mut impl Clock,
    driver: &mut impl Driver,
) -> std::result::Result<Selection, (Error, Vec<String>)> {
    let mut selection = Selection(Vec::new());
    let mut first = None;
    let mut failed = Vec::new();
    for room in config.managed_rooms() {
        let mut observe = || {
            let scan = tick.scan(room)?;
            let target = Target {
                title: room.name.clone(),
                id: room.chat_id.clone(),
                scan_id: scan.scan_id,
                window_id: scan.window_id,
                now_ms: tick.at_ms,
            };
            let observation = driver.observe(&target)?;
            observation.verify_at(&target, clock.now_ms()?)?;
            Ok((target, observation))
        };
        match observe() {
            Ok(pair) => selection.0.push(pair),
            Err(reason) => {
                first.get_or_insert(reason);
                failed.push(room.slug.clone());
            }
        }
    }
    match first {
        Some(reason) => Err((reason, failed)),
        None => Ok(selection),
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Publication {
    destination: String,
    envelope: Value,
    existing: bool,
    different: bool,
}

fn differs(first: &Value, observed: &Value) -> bool {
    let mut normalized = first.clone();
    normalized["message"]["captured_at"] = observed["message"]["captured_at"].clone();
    normalized != *observed
}

/// What a live cycle did with one managed room.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    /// With the time at which the helper made the dump.
    Read(u64),
    Failed,
    /// An earlier failure, a stop or a pause ended the cycle before this room.
    NotOpened,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Intent {
    at_ms: u64,
    /// When a live cycle began. Its claim counts from here, whatever
    /// heartbeats follow while the batch waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_ms: Option<u64>,
    manual: bool,
    gaps: BTreeMap<String, bool>,
    messages: Vec<Publication>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, Vec<Capture>>,
    /// Every managed room of a live cycle. A recording has none, because it
    /// is only planned when each room was read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rooms: BTreeMap<String, Outcome>,
    /// A stop or a pause ended the live cycle before its last room. Its run
    /// stays due, and nothing is said about the environment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cut: bool,
    next: Box<Progress>,
}

/// What an error says when a live cycle ends with it.
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    /// The root is damaged, or no longer belongs to this relay.
    Root,
    /// The helper or the app cannot go on. Only reading a room finds that.
    Reading,
    /// A room, or something else that can pass.
    Cycle,
    /// No live cycle ends with it.
    Elsewhere,
}

fn origin(error: Error) -> Origin {
    use Error::*;
    // There is no wildcard, so that a new error has to be placed here.
    match error {
        Storage | Checkpoint | Marker | LiveRoot | Binding | BindingCorrupt
        | IdentityUnavailable | Isolation | NonCanonical | MissingDirectory | Incumbent
        | Request => Origin::Root,
        Helper | Permission | Protected | Screen | BatchFull => Origin::Reading,
        // Two rows of one view can be in conflict too, which fails only its room.
        Conflict | Invalid | Driver | Selection | Busy | UnreadableMessage | MissingCapture
        | MessageIdentity | StaleDump | Expired | Clock | Exhausted | Registry => Origin::Cycle,
        Forbidden | OperatorToken | FileConfirmation | PublicationPending | StaleRevision
        | PortBusy | Listen | Paused | RetryLater | Recording | Blocked | Untrusted | Service
        | ServiceBinding | StartTimeout | PauseUnconfirmed => Origin::Elsewhere,
    }
}

/// Whether an error ends the loop. Any other error can pass, so it is reported
/// and the cycle is tried again. A conflict that reaches the loop is one with
/// what the bus or the root holds.
#[cfg(any(test, feature = "live"))]
fn ends(error: Error) -> bool {
    error == Error::Conflict || origin(error) == Origin::Root
}

/// Whether a state that was blocked by `then` when its cycle was cut can say
/// `now` while the batch of that cycle waits. Only a publication that failed
/// changes it, and that never ends with what only reading finds.
fn keeps(then: Error, now: Error) -> bool {
    match origin(then) {
        Origin::Root => false,
        Origin::Elsewhere => then == now,
        Origin::Reading | Origin::Cycle => then == now || origin(now) == Origin::Cycle,
    }
}

/// Drop every request, so that none is applied later or for another owner. The
/// newest one goes last, so a crash never leaves only an older one.
fn forget(dir: &File) -> Result<()> {
    for name in [TAKEN, REQUEST] {
        if !crate::storage::absent(dir, name) {
            crate::storage::discard(dir, name)?;
        }
    }
    Ok(())
}

impl Intent {
    // A checksum detects damage, not authority. Reconstruct every allowed
    // relative destination from the pinned identity and the bound registry.
    // `outer` is the state that holds this intent.
    fn validate(&self, config: &Runtime, outer: &Progress) -> Result<()> {
        let finished = time(self.at_ms)?;
        let managed = config.managed_rooms();
        let live = config.is_live();
        let outcome = |slug: &str| {
            if live {
                self.rooms.get(slug).copied()
            } else {
                Some(Outcome::Read(self.at_ms))
            }
        };
        let (mut read, mut failed, mut left) = (0, 0, 0);
        for room in &managed {
            let (gap, failing) = (
                self.gaps.contains_key(&room.slug),
                self.next.failures.contains_key(&room.slug),
            );
            let agrees = match outcome(&room.slug) {
                Some(Outcome::Read(at)) => {
                    read += 1;
                    at <= self.at_ms && gap && !failing
                }
                Some(Outcome::Failed) => {
                    failed += 1;
                    !gap && failing
                }
                Some(Outcome::NotOpened) => {
                    left += 1;
                    !gap && (self.cut || self.next.blocked.is_some())
                }
                None => false,
            };
            // Nothing is learned about a room that was not read.
            if !agrees || (!gap && !self.next.remembers(outer, &room.name)) {
                return Err(Error::Checkpoint);
            }
        }
        let new = self.messages.iter().filter(|item| !item.existing).count();
        if self.next.pending.is_some()
            || self.next.paused_by_gate
            || outer.health.messages.checked_add(new as u64) != Some(self.next.health.messages)
            || outer.health.cycles.checked_add(1) != Some(self.next.health.cycles)
            || self.next.config != outer.config
            || self.next.health.send_enabled
            || self.next.health.pending
            || self.next.last_tick_ms != self.at_ms
            || self.next.health.last_cycle_finished.as_deref() != Some(finished.as_str())
            || self.rooms.len() != if live { managed.len() } else { 0 }
            || (live && !self.files.is_empty())
            // A cycle that read nothing pins nothing.
            || read == 0
            || self.gaps.len() != read
            || if self.cut {
                left == 0
            } else {
                self.next.blocked.is_some() && failed == 0
            }
            || !self.next.counted(config)
            || self.start_ms.is_some() != live
            || self
                .start_ms
                .is_some_and(|start| !self.settled(config, outer, start))
            || self.next.health.truncated != self.gaps.values().filter(|v| **v).count()
            || self.messages.len() > self.gaps.len() * messages::WINDOW
        {
            return Err(Error::Checkpoint);
        }
        let mut destinations = BTreeSet::new();
        for item in &self.messages {
            let msg = &item.envelope["message"];
            if item.envelope["schema"] != "kakao-msg/v1"
                || item.envelope["provider"] != "kakao"
                || item.envelope["kind"] != "message"
            {
                return Err(Error::Checkpoint);
            }
            let room = config
                .rooms
                .iter()
                .find(|r| r.managed && msg["room_slug"] == r.slug && msg["chat"] == r.name)
                .ok_or(Error::Checkpoint)?;
            match outcome(&room.slug) {
                Some(Outcome::Read(at)) if msg["captured_at"] == time(at)? => {}
                _ => return Err(Error::Checkpoint),
            }
            let hash = msg["id"]
                .as_str()
                .and_then(|id| id.strip_prefix("sha256:"))
                .filter(|s| files::valid_hash(s))
                .ok_or(Error::Checkpoint)?;
            let sent = crate::bus::timestamp(msg["sent_at"].as_str().ok_or(Error::Checkpoint)?)
                .map_err(|_| Error::Checkpoint)?;
            let expected = format!(
                "messages/{}/{}-{}.json",
                room.slug,
                sent.format("%Y-%m-%d/%H%M%S"),
                &hash[..8]
            );
            if item.destination != expected || !destinations.insert(&item.destination) {
                return Err(Error::Checkpoint);
            }
        }
        Ok(())
    }

    /// Whether the newest message of a room is its watermark, or an older one
    /// still is. A watermark without its message would hide that message.
    fn marked(&self, outer: &Progress, room: &str) -> bool {
        let time = |text: &str| crate::bus::timestamp(text).ok();
        let mark = |state: &Progress| state.dedupe.high_water.get(room).and_then(|at| time(at));
        let sent = self.messages.iter().map(|item| &item.envelope["message"]);
        let newest = sent
            .filter(|msg| msg["chat"] == room)
            .filter_map(|msg| msg["sent_at"].as_str().and_then(time))
            .max();
        mark(&self.next) == mark(outer).max(newest)
    }

    /// Whether the claim, the order of the rooms, the failures and the health
    /// of a live cycle agree. A blocked one only moves the time of the next
    /// try, and one that was cut moves nothing. A pause and its heartbeats can
    /// change `outer` while the batch waits, and publishing takes the pause
    /// from there.
    fn settled(&self, config: &Runtime, outer: &Progress, start: u64) -> bool {
        let next = &self.next;
        let mut claims = outer.claims.clone();
        // A pause that came later does not undo the claim.
        claims.paused = false;
        // It counts for the entry that had passed when the cycle began.
        let claimed = self.manual
            || if self.cut {
                claims.due(&config.schedule, start, false) == Ok(true)
            } else if next.blocked.is_some() {
                claims.due(&config.schedule, start, false) == Ok(true)
                    && claims.blocked(self.at_ms).is_ok()
            } else {
                claims.claim(&config.schedule, start, false).is_ok()
            };
        claims.paused = next.claims.paused;
        // The room that ended the cycle failed, and none after it was opened.
        let order = config.rooms_from(outer.resume.as_deref());
        let opened = |slug: &str| self.rooms.get(slug) != Some(&Outcome::NotOpened);
        let tried = order.iter().take_while(|room| opened(&room.slug)).count();
        let (tried, left) = order.split_at(tried);
        // Each view was still fresh after the start and the views before it.
        let mut latest = start;
        // The saved time of the last cycle has whole seconds.
        let ended = outer.health.last_cycle_finished.as_deref();
        let after = ended.is_none_or(|ended| {
            crate::bus::timestamp(ended)
                .is_ok_and(|ended| ended.timestamp_millis() <= start.cast_signed())
        });
        let fresh = tried.iter().all(|room| match self.rooms.get(&room.slug) {
            Some(Outcome::Read(at)) => {
                let fresh = at.saturating_add(MAX_AGE_MS) >= latest;
                latest = latest.max(*at);
                fresh
            }
            _ => true,
        });
        let last = tried
            .last()
            .map(|room| &room.slug)
            .filter(|slug| self.rooms.get(*slug) == Some(&Outcome::Failed));
        let resumed = match next.blocked {
            // It keeps what blocked an earlier cycle and adds nothing. That
            // stays in `outer` until this batch is published.
            _ if self.cut => {
                next.resume == outer.resume
                    && next
                        .blocked
                        .is_none_or(|then| outer.blocked.is_some_and(|now| keeps(then, now)))
            }
            None => next.resume.is_none(),
            Some(Error::BatchFull) => last.is_some() && next.resume.as_ref() == last,
            // What the helper or the app can end a cycle with.
            Some(reason) if origin(reason) == Origin::Reading => {
                last.is_some() && next.resume == outer.resume
            }
            Some(_) => false,
        };
        let failed: Vec<_> = self
            .rooms
            .iter()
            .filter(|(_, outcome)| **outcome == Outcome::Failed)
            .map(|(slug, _)| slug.clone())
            .collect();
        let mut counts = Progress {
            failures: outer.failures.clone(),
            failure_cycles: outer.failure_cycles.clone(),
            ..Progress::default()
        };
        start <= self.at_ms
            && after
            && claimed
            && config
                .managed_rooms()
                .iter()
                .all(|room| self.marked(outer, &room.name))
            && claims == next.claims
            && fresh
            && resumed
            && !left.iter().any(|room| opened(&room.slug))
            && counts
                .update_failures(config, start, opened, &failed)
                .is_ok()
            && counts.failures == next.failures
            && counts.failure_cycles == next.failure_cycles
            // One that was cut keeps what was known before it. That may be
            // nothing, and the outer state can have been blocked since then.
            && (next.health.ready == next.blocked.is_none()
                || (self.cut && !next.health.ready))
            && next.health.failed_rooms == next.failures.len()
    }
}

// The committed cursor stays in place until all pinned publications finish.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
struct Progress {
    config: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    file_ledger: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    last_tick_ms: u64,
    claims: Claims,
    health: Health,
    dedupe: RelayState,
    pending: Option<Intent>,
    /// The takeover gate set this pause, not the operator. It is no evidence.
    /// Any ordinary pause or resume removes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    paused_by_gate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked: Option<Error>,
    /// The room that did not fit into the last batch. The next cycle begins
    /// with it. This is only an order: the run stays due, so a relay that does
    /// not know it still reads every room. A rollback notes it for the next
    /// takeover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    failures: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    failure_cycles: BTreeMap<String, String>,
    // Kept out of the legacy dedupe mirror. At most one day per retained ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dates: BTreeMap<String, BTreeMap<String, String>>,
}

impl Progress {
    /// The one loader. `file` returns a file of the local directory and
    /// `vacant` tells whether the bus is empty. Both are only asked for what
    /// this state needs.
    fn parse(
        file: impl Fn(&str) -> Result<Option<Vec<u8>>>,
        vacant: impl Fn() -> Result<bool>,
        config: &mut Runtime,
    ) -> Result<Self> {
        let key = config.key()?;
        if file("snapshot.sha256")?.is_some() {
            return Err(Error::Conflict);
        }
        let mut saved = file("progress.json")?;
        if saved.is_none() {
            if vacant()? && file("dedupe.json")?.is_none() {
                return Ok(Self {
                    config: key,
                    ..Self::default()
                });
            }
            // A reader without the lock can ask right before the first save.
            // Nothing else is written before it, so the state is there by now.
            saved = file("progress.json")?;
        }
        let bytes = saved.ok_or(Error::Checkpoint)?;
        let (_, _, state): (String, String, Self) =
            serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint)?;
        if state.file_ledger && file("file-claims.json")?.is_none() {
            return Err(Error::Checkpoint);
        }
        for (slug, priority) in &state.overrides {
            let room = config
                .rooms
                .iter_mut()
                .find(|r| &r.slug == slug)
                .ok_or(Error::Checkpoint)?;
            if !matches!(priority.as_str(), "high" | "medium" | "low") {
                return Err(Error::Checkpoint);
            }
            room.managed = true;
            room.priority.clone_from(priority);
        }
        // The state is read back in the one form it is saved in, with its
        // version and checksum. A key that is there twice would hide one of
        // its values from every check below.
        if state.sealed()? != bytes
            || state.health.send_enabled
            || (state.claims.is_started() && !config.is_live())
            || !state.counted(config)
            || state.health.truncated > config.rooms.len()
            || state
                .health
                .last_cycle_finished
                .as_deref()
                .is_some_and(|s| crate::bus::timestamp(s).is_err())
        {
            return Err(Error::Checkpoint);
        }
        if state.config != key {
            return Err(Error::Conflict);
        }
        if let Some(intent) = &state.pending {
            if state.claims.is_started() != config.is_live()
                || intent.next.file_ledger != state.file_ledger
                || (!intent.files.is_empty() && !state.file_ledger)
                || intent.next.overrides != state.overrides
                || intent
                    .files
                    .keys()
                    .any(|slug| !config.rooms.iter().any(|r| r.managed && &r.slug == slug))
            {
                return Err(Error::Checkpoint);
            }
            intent.validate(config, &state)?;
        }
        Ok(state)
    }

    /// Whether this state knows the same about a room as the one before it.
    fn remembers(&self, before: &Self, room: &str) -> bool {
        let (new, old) = (&self.dedupe, &before.dedupe);
        new.rings.get(room) == old.rings.get(room)
            && new.retry.get(room) == old.retry.get(room)
            && new.high_water.get(room) == old.high_water.get(room)
            && self.dates.get(room) == before.dates.get(room)
    }

    /// Failures only name managed rooms, and agree with the reported number.
    fn counted(&self, config: &Runtime) -> bool {
        self.health.failed_rooms <= config.rooms.len()
            && self.failures.iter().all(|(slug, count)| {
                *count > 0 && config.rooms.iter().any(|r| r.managed && &r.slug == slug)
            })
            && (self.failures.is_empty() || self.failures.len() == self.health.failed_rooms)
    }

    /// Pause or resume, in one save with who asked for it.
    fn set_pause(
        &mut self,
        config: &Runtime,
        session: &Session,
        paused: bool,
        by_gate: bool,
    ) -> Result<()> {
        self.claims.paused = paused;
        self.paused_by_gate = by_gate;
        match self.latest(config) {
            Some(at) => self.heartbeat(config, at)?,
            None => self.presence(),
        }
        self.save(session, &mut || Ok(()))?;
        self.finish(session, &mut || Ok(()))
    }

    /// The last time this state knows. A live root has none before its first
    /// start, which can come long after the last cycle of the old relay.
    fn latest(&self, config: &Runtime) -> Option<u64> {
        let last = self.claims.since().max(Some(self.last_tick_ms));
        if last > Some(0) {
            return last;
        }
        config.ticks.iter().flatten().next().map(|tick| tick.at_ms)
    }

    fn save(&self, session: &Session, guard: &mut impl FnMut() -> Result<()>) -> Result<()> {
        let file = session.local().join("progress.json");
        let bytes = self.sealed()?;
        // The guard runs again right before the file is replaced.
        session.put(&file, &bytes, false, &mut || {
            guard()?;
            session.check_progress()
        })?;
        session.saved_progress(bytes);
        Ok(())
    }

    /// The bytes of the saved state. The checksum finds damage. It does not
    /// vouch for a state that someone edited.
    fn sealed(&self) -> Result<Vec<u8>> {
        encode(&("achan-relay-progress/v2", digest(self)?, self))
    }

    /// Count one failure per room and cycle, or per daily run. A room that was
    /// not `observed` keeps its count.
    fn update_failures(
        &mut self,
        config: &Runtime,
        at: u64,
        observed: impl Fn(&str) -> bool,
        failed: &[String],
    ) -> Result<()> {
        let cycle = match &config.schedule {
            Schedule::Daily { .. } => {
                // A live run counts for the day of its entry.
                let entry = config.schedule.entry(at)?.filter(|_| config.is_live());
                let day = crate::schedule::kst(entry.unwrap_or(at))?;
                day.date().to_string()
            }
            Schedule::Interval { .. } => at.to_string(),
        };
        self.failures.retain(|slug, _| {
            config
                .rooms
                .iter()
                .any(|room| room.managed && &room.slug == slug)
        });
        for room in config.managed_rooms() {
            let slug = &room.slug;
            if !observed(slug) {
                continue;
            }
            if !failed.contains(slug) {
                self.failures.remove(slug);
                continue;
            }
            if self.failure_cycles.get(slug) == Some(&cycle) {
                continue;
            }
            self.failure_cycles.insert(slug.clone(), cycle.clone());
            let count = self.failures.entry(slug.clone()).or_default();
            *count = count.saturating_add(1);
        }
        self.failure_cycles
            .retain(|slug, _| self.failures.contains_key(slug));
        self.health.failed_rooms = self.failures.len();
        Ok(())
    }

    fn presence(&mut self) {
        self.health.paused = self.claims.paused;
        self.health.state = self.condition().into();
        self.health.pending = self.pending.is_some();
    }

    fn condition(&self) -> &'static str {
        if self.claims.paused {
            "paused"
        } else {
            "running"
        }
    }

    fn heartbeat(&mut self, config: &Runtime, at: u64) -> Result<()> {
        self.presence();
        self.health.heartbeat_at = time(at)?;
        // A live root owes nothing from before its first start.
        self.health.schedule_due = if config.is_live() {
            self.claims.begun(at).scheduled(&config.schedule, at)?
        } else {
            self.claims.scheduled(&config.schedule, at)?
        };
        Ok(())
    }

    /// Only tell the bus that the relay still runs, and what is in its way
    /// now. The saved state stays, so this also shows a time behind it.
    #[cfg(any(test, feature = "live"))]
    fn beat(
        &self,
        schedule: &Schedule,
        session: &Session,
        at: u64,
        reason: Option<Error>,
    ) -> Result<()> {
        let mut health = self.health.clone();
        health.state = self.condition().into();
        health.heartbeat_at = time(at)?;
        // At a time behind the state, nothing new is known about the schedule.
        if let Ok(due) = self.claims.begun(at).scheduled(schedule, at) {
            health.schedule_due = due;
        }
        health.ready &= reason.is_none();
        self.show(session, &health, reason.or(self.blocked), &mut || Ok(()))
    }

    /// The status goes first. The state is what the next start relies on.
    pub(crate) fn finish(
        &self,
        session: &Session,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        self.show(session, &self.health, self.blocked, guard)?;
        self.save(session, guard)
    }

    fn show(
        &self,
        session: &Session,
        h: &Health,
        blocked: Option<Error>,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let failing: Vec<_> = self
            .failures
            .iter()
            .map(|(slug, count)| json!({"slug":slug, "count":count}))
            .collect();
        // A live root that was paused before its first read has no time yet.
        let heartbeat = Some(&h.heartbeat_at).filter(|at| !at.is_empty());
        let mut status = json!({"state":h.state,"heartbeat_at":heartbeat,
            "last_cycle_finished":h.last_cycle_finished, "schedule_due":h.schedule_due,
            "kakao":{"ready":h.ready},"send_enabled":false,
            "rooms_failing":failing,
            "truncated_last_cycle":h.truncated});
        // A replay has the exact status of the old relay.
        if session.is_live() {
            status["blocked"] = json!(blocked.map(Error::code));
        }
        session.put(
            &session.bus().join("status/relay.json"),
            &encode(&status)?,
            false,
            guard,
        )
    }
}

struct Relay<'a> {
    session: &'a Session,
    config: &'a Runtime,
    tick: &'a Tick,
    state: &'a mut Progress,
    manual: bool,
}

impl Relay<'_> {
    fn cycle(&mut self, clock: &mut impl Clock, driver: &mut impl Driver) -> Result<Health> {
        let tick = self.tick;
        let at = tick.at_ms;
        let schedule = &self.config.schedule;
        let session = self.session;
        let state = &mut *self.state;
        let manual = state.pending.as_ref().map_or(self.manual, |p| p.manual);
        // A paused run only emits heartbeats, even with a manual intent on disk.
        if (!self.manual && state.claims.paused) || !state.claims.due(schedule, at, manual)? {
            return state.idle(self.config, session, at);
        }

        let selection = match preflight(self.config, tick, clock, driver) {
            Ok(s) => s,
            Err((reason, failed)) => {
                let mut blocked = state.clone();
                blocked.block(at, manual, reason)?;
                blocked.update_failures(self.config, at, tick.observed(manual), &failed)?;
                blocked.heartbeat(self.config, blocked.last_tick_ms)?;
                blocked.finish(session, &mut || Ok(()))?;
                *state = blocked;
                return Err(reason);
            }
        };
        let mut guard = || selection.check(clock);
        if state.pending.is_none() {
            let mut pinned = state.clone();
            let mut intent = pinned.plan(self.config, tick, manual, session)?;
            if !intent.files.is_empty() && !pinned.file_ledger {
                files::initialize(session, &mut guard)?;
                pinned.file_ledger = true;
                intent.next.file_ledger = true;
            }
            pinned.pending = Some(intent);
            pinned.health.pending = true;
            pinned.save(session, &mut guard)?;
            *state = pinned;
        }

        // The recording still supplies the target and clock checks above.
        state.publish(self.config, session, &mut guard)
    }
}

impl Progress {
    /// Only report. Nothing is due, or the relay is paused.
    fn idle(&mut self, config: &Runtime, session: &Session, at: u64) -> Result<Health> {
        self.last_tick_ms = at;
        self.heartbeat(config, at)?;
        self.finish(session, &mut || Ok(()))?;
        Ok(self.health.clone())
    }

    /// The environment failed. The slot stays due and is tried again later.
    fn block(&mut self, at: u64, manual: bool, reason: Error) -> Result<()> {
        // A recovery recheck can update health, never the pinned intent,
        // retry deadline or a later paused heartbeat.
        if !manual && self.pending.is_none() {
            self.claims.blocked(at)?;
        }
        self.last_tick_ms = self.last_tick_ms.max(at);
        self.blocked = Some(reason);
        self.health.ready = false;
        Ok(())
    }

    /// Never replace an unfinished scheduled batch with a manual one.
    fn admit(&self, manual: bool) -> Result<()> {
        if !manual || self.pending.as_ref().is_none_or(|p| p.manual) {
            Ok(())
        } else if self.claims.paused {
            Err(Error::Paused)
        } else {
            Err(Error::RetryLater)
        }
    }

    /// The bus must not hold a status before the first progress is saved.
    /// Without progress, only an empty bus is accepted.
    fn begin(&self, session: &Session) -> Result<()> {
        if self.last_tick_ms == 0 && self.pending.is_none() {
            self.save(session, &mut || Ok(()))?;
        }
        Ok(())
    }

    /// Put the pinned intent on the bus. Never derive publications, gaps or
    /// dedupe state from a source again.
    fn publish(
        &mut self,
        config: &Runtime,
        session: &Session,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<Health> {
        let intent = self.pending.as_ref().ok_or(Error::Checkpoint)?;
        let mut next = (*intent.next).clone();
        let rooms = json!({"updated_at":time(intent.at_ms)?,"rooms":config.rooms});
        session.put(
            &session.bus().join("rooms/rooms.json"),
            &encode(&rooms)?,
            false,
            guard,
        )?;
        for item in &intent.messages {
            let path = session.bus().join(&item.destination);
            if let Some(prior) = session.existing_message(&path, &item.envelope)? {
                // Exact bytes from a partial publication are already counted
                // by the saved plan. A different first capture wins as well.
                if !item.existing && prior != item.envelope {
                    next.health.messages = next
                        .health
                        .messages
                        .checked_sub(1)
                        .ok_or(Error::Checkpoint)?;
                }
                if !item.different && differs(&prior, &item.envelope) {
                    next.health.content_differences = next
                        .health
                        .content_differences
                        .checked_add(1)
                        .ok_or(Error::Checkpoint)?;
                }
            } else if item.existing {
                // The checkpoint holds the observation, not the first capture.
                return Err(Error::MissingCapture);
            } else {
                session.put(&path, &encode(&item.envelope)?, true, guard)?;
            }
        }
        for room in config.managed_rooms() {
            if let Some(files) = intent.files.get(&room.slug) {
                files::capture(
                    session,
                    &room.slug,
                    &room.name,
                    intent.at_ms,
                    &config.file_limits.clone().unwrap_or_default(),
                    files,
                    guard,
                )?;
            }
        }
        if next.file_ledger {
            next.health.pending_files = files::pending(session)?;
        }
        next.revision = self.revision;
        session.put(
            &session.local().join("dedupe.json"),
            &encode(&next.dedupe)?,
            false,
            guard,
        )?;
        // Pause and heartbeat controls may have advanced during recovery.
        next.claims.paused = self.claims.paused;
        next.paused_by_gate = self.paused_by_gate;
        next.last_tick_ms = next.last_tick_ms.max(self.last_tick_ms);
        next.heartbeat(config, next.last_tick_ms)?;
        next.finish(session, guard)?;
        *self = next;
        Ok(self.health.clone())
    }

    /// The state after this batch, before any room is added to it.
    fn draft(&self, session: &Session) -> Result<Self> {
        session.verify_binding()?;
        session.check_output(&session.bus().join("rooms/rooms.json"))?;
        session.check_output(&session.bus().join("status/relay.json"))?;
        session.check_output(&session.local().join("dedupe.json"))?;
        let mut next = self.clone();
        // Not part of the batch. It is carried over when the batch finishes.
        next.paused_by_gate = false;
        Ok(next)
    }

    /// Add what one room showed to `next` and to the publications.
    fn collect(
        &mut self,
        next: &mut Self,
        session: &Session,
        room: &Room,
        scan: messages::Scan,
        messages: &mut Vec<Publication>,
    ) -> Result<()> {
        let comparisons = scan.suppressed.into_iter().map(|event| (event, true));
        for (event, suppressed) in
            comparisons.chain(scan.events.into_iter().map(|event| (event, false)))
        {
            let destination = format!("messages/{}/{}/{}", room.slug, event.day, event.name);
            let prior = match session
                .existing_message(&session.bus().join(&destination), &event.envelope)
            {
                // This row is comparison-only. An unavailable, oversized,
                // malformed or foreign record provides no evidence and is
                // never written. An error would keep the room blocked until
                // someone repairs an old file.
                Ok(None) | Err(Error::UnreadableMessage | Error::MessageIdentity) if suppressed => {
                    continue;
                }
                // A link in the bus of a live root is no matter of this row.
                Err(Error::Isolation) if suppressed && !session.is_live() => continue,
                result => result?,
            };
            let different = prior.as_ref().is_some_and(|p| differs(p, &event.envelope));
            if different {
                next.health.content_differences = next
                    .health
                    .content_differences
                    .checked_add(1)
                    .ok_or(Error::Checkpoint)?;
            }
            next.dates
                .entry(room.name.clone())
                .or_default()
                .entry(event.hash.clone())
                .and_modify(|day| {
                    if *day < event.day {
                        day.clone_from(&event.day);
                    }
                })
                .or_insert(event.day.clone());
            if suppressed {
                continue;
            }
            if prior.is_none() {
                next.health.messages = next
                    .health
                    .messages
                    .checked_add(1)
                    .ok_or(Error::Checkpoint)?;
            }
            messages::record(&mut self.dedupe, &room.name, &event, false)?;
            messages::record(&mut next.dedupe, &room.name, &event, true)?;
            messages.push(Publication {
                destination,
                existing: prior.is_some(),
                different,
                // Store only the planned recording, never an untrusted
                // bus payload. Existing identities always win on disk.
                envelope: event.envelope,
            });
        }
        Ok(())
    }

    /// Finish the batch. The caller already set the claim, the failures and
    /// whether the relay is ready.
    fn seal(&mut self, config: &Runtime, at: u64, gaps: &BTreeMap<String, bool>) -> Result<()> {
        let managed = config.managed_rooms();
        for (room, dates) in &mut self.dates {
            // A room that was not read keeps what is known about it.
            if managed
                .iter()
                .any(|r| &r.name == room && !gaps.contains_key(&r.slug))
            {
                continue;
            }
            dates.retain(|hash, _| {
                self.dedupe
                    .rings
                    .get(room)
                    .is_some_and(|ring| ring.contains(hash))
            });
        }
        self.last_tick_ms = at;
        self.health.truncated = gaps.values().filter(|v| **v).count();
        self.health.last_cycle_finished = Some(time(at)?);
        self.health.cycles = self.health.cycles.checked_add(1).ok_or(Error::Checkpoint)?;
        self.heartbeat(config, at)
    }

    fn plan(
        &mut self,
        config: &Runtime,
        tick: &Tick,
        manual: bool,
        session: &Session,
    ) -> Result<Intent> {
        let mut next = self.draft(session)?;
        let at = tick.at_ms;
        let captured = time(at)?;
        let mut gaps = BTreeMap::new();
        let mut messages = Vec::new();
        let mut files = BTreeMap::new();
        let limits = config.file_limits.clone().unwrap_or_default();
        for room in config.managed_rooms() {
            let input = tick.scan(room)?;
            if !input.files.is_empty() {
                limits.check(&input.files, at)?;
                files.insert(room.slug.clone(), input.files.clone());
            }
            let scan = messages::normalize(
                &room.name,
                &room.slug,
                &captured,
                &input.rows,
                &mut next.dedupe,
                self.dates.get(&room.name),
                &|ids| session.stored_messages(&room.slug, ids),
            )?;
            gaps.insert(room.slug.clone(), scan.gap);
            self.collect(&mut next, session, room, scan, &mut messages)?;
        }
        next.claims.claim(&config.schedule, at, manual)?;
        next.health.ready = true;
        next.blocked = None;
        next.update_failures(config, at, tick.observed(manual), &[])?;
        next.seal(config, at, &gaps)?;
        let intent = Intent {
            at_ms: at,
            start_ms: None,
            manual,
            messages,
            files,
            gaps,
            rooms: BTreeMap::new(),
            cut: false,
            next: Box::new(next),
        };
        intent.validate(config, self)?;
        Ok(intent)
    }
}

/// Whether the marker names a live root. It says nothing else about it.
pub fn is_live(root: &Path) -> bool {
    Opened::at(root).and_then(|opened| opened.marked()) == Ok(true)
}

/// Only the marked synthetic recording is accepted, whatever features this
/// crate was built with. Run is finite there and consumes remaining ticks. Once
/// consumes a single manual tick.
pub fn run(root: &Path, action: RelayAction) -> Result<Health> {
    use RelayAction::*;
    Session::look(root, false)?;
    if let Panel(port) = action {
        return operator::serve(root, port);
    }
    if matches!(action, Doctor | Status) {
        return look(root, action);
    }
    // Settings that are refused leave no binding behind.
    let (session, (config, mut state)) = Session::acquire_after(root, |session| {
        session.recorded()?;
        session.opened()?.load()
    })?;
    apply(&config, &mut state, Some(&session), action)
}

fn look(root: &Path, action: RelayAction) -> Result<Health> {
    let (config, mut state) = Opened::at(root)?.load()?;
    apply(&config, &mut state, None, action)
}

impl Opened {
    /// A session for recorded input also refuses settings of the live form.
    /// A root without settings holds a single snapshot.
    pub(crate) fn replays(&self) -> Result<()> {
        let settings = fetch(&self.local, "runtime.json".as_ref())?;
        if settings.is_some() && Runtime::parse(settings)?.is_live() {
            return Err(Error::Marker);
        }
        Ok(())
    }

    fn load(&self) -> Result<(Runtime, Progress)> {
        let file = |name: &str| fetch(&self.local, name.as_ref());
        let mut config = Runtime::parse(file("runtime.json")?)?;
        // The marker and the settings must name the same kind of root.
        if self.marked()? != config.is_live() {
            return Err(Error::Marker);
        }
        let state = Progress::parse(file, || empty(&self.bus), &mut config)?;
        Ok((config, state))
    }
}

fn apply(
    config: &Runtime,
    state: &mut Progress,
    session: Option<&Session>,
    action: RelayAction,
) -> Result<Health> {
    use RelayAction::*;
    let ticks = config.ticks()?;
    let start = ticks.partition_point(|t| t.at_ms <= state.last_tick_ms);
    let upcoming = ticks.get(start);
    // Paused heartbeats can advance beyond an unfinished tick. Recover
    // that exact tick first, without replaying ticks skipped during pause.
    let pending = state
        .pending
        .as_ref()
        .map(|intent| {
            ticks
                .iter()
                .find(|t| t.at_ms == intent.at_ms)
                .ok_or(Error::Conflict)
        })
        .transpose()?;
    let latest = state.latest(config).ok_or(Error::Recording)?;
    state.heartbeat(config, latest)?;
    let Some(session) = session else {
        if action == Doctor {
            let tick = pending
                .or(upcoming)
                .unwrap_or_else(|| ticks.last().unwrap());
            preflight(config, tick, &mut tick.clock(), &mut Frames(config, tick))
                .map_err(|(reason, _)| reason)?;
            state.health.ready = true;
        }
        return Ok(state.health.clone());
    };
    if matches!(action, Pause | Resume) {
        state.set_pause(config, session, action == Pause, false)?;
        return Ok(state.health.clone());
    }
    state.admit(action == Once)?;
    if pending.is_none() && upcoming.is_none() && action == Once {
        return Err(Error::Exhausted);
    }
    state.begin(session)?;
    let retry = pending.filter(|_| !state.claims.paused || action == Once);
    let ticks = ticks[start..]
        .iter()
        .filter(|tick| retry.is_none_or(|t| tick.at_ms > t.at_ms));
    for tick in retry.into_iter().chain(ticks) {
        let result = Relay {
            session,
            config,
            tick,
            state: &mut *state,
            manual: action == Once,
        }
        .cycle(&mut tick.clock(), &mut Frames(config, tick));
        if action == Once {
            return result;
        }
        if let Err(e) = result
            && (state.pending.is_some()
                || state.last_tick_ms != tick.at_ms
                || state.blocked != Some(e))
        {
            return Err(e);
        }
    }
    // Do not turn an exhausted recording into a success after restart.
    if !state.claims.paused && (state.blocked.is_some() || state.health.failed_rooms > 0) {
        return Err(state.blocked.unwrap_or(Error::Driver));
    }
    Ok(state.health.clone())
}
