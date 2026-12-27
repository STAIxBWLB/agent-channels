//! Turn a private copy of the incumbent relay's state into a checkpoint.
//! Nothing is written into the copy, and facts come from file contents only,
//! never from file times. State without an equal in a checkpoint is a blocker,
//! and a blocked export writes nothing.
use super::*;
use crate::storage::{absent, create, entries, regular};
use serde::de::{
    DeserializeOwned, DeserializeSeed, Deserializer, Error as _, IgnoredAny, IntoDeserializer,
    MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer,
};
use std::{marker::PhantomData, os::unix::fs::PermissionsExt};

/// The prefix of the incumbent's daily markers, and its older single file.
const CLAIMED_DAY: &str = "daily-claimed-";
const CLAIMED_LAST: &str = "daily-claimed-kst-date";
/// The seconds between cycles that the incumbent uses without a setting, and
/// the fewest it accepts. It raises a smaller number.
const INTERVAL: u64 = 300;
const INTERVAL_MIN: u64 = 60;

/// Counts and fixed names only. No room, account, path or message content.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Export {
    pub written: bool,
    pub blockers: Vec<&'static str>,
    pub rooms: usize,
    /// Rooms with incumbent history that achan's configuration does not name.
    pub rooms_left_out: usize,
    pub remembered_messages: usize,
    /// Older messages beyond the number achan remembers per room.
    pub messages_left_out: usize,
    /// Entries of the incumbent's unused retry list.
    pub retries_left_out: usize,
    pub failed_rooms: usize,
    pub requests_pending: usize,
    pub requests_done: usize,
    /// Finished requests without a confirmed send. None is sent again.
    pub sends_unconfirmed: usize,
    pub unknown_fields: usize,
}

type Lists = BTreeMap<String, Vec<String>>;

/// The parts of the incumbent's settings that must agree. Everything else is
/// ignored, because that file also holds a secret.
#[derive(Deserialize)]
struct Settings {
    /// Without this block the incumbent collects at an interval. It refuses
    /// an empty one.
    #[serde(default, deserialize_with = "present")]
    schedule: Option<Daily>,
    #[serde(default = "interval")]
    poll_interval_seconds: u64,
    #[serde(default)]
    files: Saving,
    #[serde(default)]
    chats: Vec<Chat>,
}

#[derive(Deserialize)]
struct Daily {
    time: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Saving {
    enabled: bool,
}

#[derive(Deserialize)]
struct Chat {
    #[serde(default)]
    name: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    send_allowed: bool,
    #[serde(default = "medium")]
    priority: String,
    #[serde(rename = "kind")]
    _kind: Option<IgnoredAny>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    value: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

fn interval() -> u64 {
    INTERVAL
}

fn medium() -> String {
    "medium".into()
}

#[derive(Deserialize)]
struct Listed {
    rooms: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    slug: String,
    chat_id: Option<String>,
    #[serde(default)]
    ambiguous: bool,
    // Known fields that achan sets itself or must not carry on.
    #[serde(rename = "last_message")]
    _message: Option<IgnoredAny>,
    #[serde(rename = "managed")]
    _managed: Option<IgnoredAny>,
    #[serde(rename = "send_allowed")]
    _send: Option<IgnoredAny>,
    #[serde(rename = "priority")]
    _priority: Option<IgnoredAny>,
    #[serde(rename = "last_activity")]
    _activity: Option<IgnoredAny>,
    #[serde(rename = "scan_row")]
    _row: Option<IgnoredAny>,
    #[serde(rename = "kind")]
    _kind: Option<IgnoredAny>,
    #[serde(rename = "candidate_kinds")]
    _kinds: Option<IgnoredAny>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Deserialize)]
struct History {
    rings: Lists,
    #[serde(default)]
    origins: BTreeMap<String, String>,
    #[serde(default)]
    high_water: BTreeMap<String, String>,
    #[serde(default)]
    resume: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    retry: Lists,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Default, Deserialize)]
struct Failing {
    #[serde(default)]
    rooms: BTreeMap<String, Object<Failed>>,
    #[serde(rename = "resolved")]
    _resolved: Option<IgnoredAny>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failed {
    #[serde(default)]
    count: u32,
    #[serde(default)]
    cycle: String,
    // How often and since when the incumbent reminded a person.
    #[serde(rename = "nights")]
    _nights: Option<IgnoredAny>,
    #[serde(rename = "night")]
    _night: Option<IgnoredAny>,
    #[serde(rename = "escalated_at")]
    _escalated: Option<IgnoredAny>,
    #[serde(rename = "blocker")]
    _blocker: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
struct Files {
    #[serde(default)]
    pending: BTreeMap<String, Vec<IgnoredAny>>,
    #[serde(default)]
    pending_aliases: BTreeMap<String, IgnoredAny>,
    /// Files that never arrived and are asked for again.
    #[serde(default)]
    dropped: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Cycles {
    schema: String,
    last_ended: Object<Ended>,
    /// The incumbent always writes this one, also when there is none.
    #[serde(deserialize_with = "Option::deserialize")]
    last_with_news: Option<Object<Ended>>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Scheduled,
    Manual,
}

/// How a cycle ended. Another word is damage.
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum End {
    Completed,
    Blocked,
    Paused,
}

/// The status that the incumbent writes every minute, also when it is idle.
/// It names the last cycle of any kind and outcome since the incumbent
/// started, whether or not its record could be written. One that could not
/// start counts too. The rest of it is ignored.
#[derive(Deserialize)]
struct Heartbeat {
    /// A new start clears the end, so a retry hides the end of a cycle before
    /// it but not that there was a later one.
    #[serde(deserialize_with = "Option::deserialize")]
    last_cycle_started: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    last_cycle_finished: Option<String>,
}

/// One night of scheduled cycles. The incumbent saves it before the record of
/// the last cycle, and goes on when that record cannot be written. It always
/// writes every field, here and in that record, except where noted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Night {
    finished_at: String,
    #[serde(deserialize_with = "day")]
    date: String,
    #[serde(deserialize_with = "word")]
    outcome: End,
    #[serde(rename = "rooms_read")]
    _read: u64,
    #[serde(rename = "rooms_failed")]
    _failed: u64,
    #[serde(rename = "new_messages")]
    _new: u64,
    #[serde(rename = "files_captured")]
    _files: u32,
    duration_seconds: i64,
    /// Only the replacement writes this, and only when a room was read.
    #[serde(default, rename = "peak_rooms_truncated", deserialize_with = "present")]
    _truncated: Option<u64>,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Ended {
    finished_at: String,
    cycle_id: String,
    #[serde(deserialize_with = "word")]
    kind: Kind,
    #[serde(deserialize_with = "word")]
    outcome: End,
    #[serde(deserialize_with = "moment")]
    started_at: String,
    #[serde(rename = "rooms_read")]
    _read: u64,
    #[serde(rename = "rooms_failed")]
    _failed: u64,
    new_messages: u64,
    files_captured: u32,
}

impl Ended {
    fn has_news(&self) -> bool {
        self.new_messages > 0 || self.files_captured > 0
    }
}

/// One finished request. Its text is never read into anything.
#[derive(Deserialize)]
struct Finished {
    schema: String,
    id: String,
    result: Option<Object<Outcome>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    ok: bool,
    #[serde(rename = "error")]
    _error: Option<String>,
    sent_at: Option<String>,
}

/// A struct that the file writes as an object. Without this, a list with the
/// values in the right order would pass for one.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        struct Only<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Only<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        from.deserialize_map(Only(PhantomData))
    }
}

/// An enum that the file writes as a string. Without this, an object with the
/// word as its only key would pass for one.
fn word<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    from: D,
) -> std::result::Result<T, D::Error> {
    T::deserialize(String::deserialize(from)?.into_deserializer())
}

fn moment<'de, D: Deserializer<'de>>(from: D) -> std::result::Result<String, D::Error> {
    let text = String::deserialize(from)?;
    crate::bus::timestamp(&text).map_err(|_| D::Error::custom("not a time"))?;
    Ok(text)
}

fn day<'de, D: Deserializer<'de>>(from: D) -> std::result::Result<String, D::Error> {
    let text = String::deserialize(from)?;
    date(&text).ok_or_else(|| D::Error::custom("not a date"))?;
    Ok(text)
}

/// Reads a whole JSON file and keeps nothing. A parser skips over the parts that
/// nobody asks for, without a look at their text, and a map keeps the last of
/// two values with one key. Both would hide damage.
struct Whole;

impl<'de> Deserialize<'de> for Whole {
    fn deserialize<D: Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        from.deserialize_any(Whole)
    }
}

impl<'de> Visitor<'de> for Whole {
    type Value = Self;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a value")
    }
    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> std::result::Result<Self, A::Error> {
        while list.next_element::<Whole>()?.is_some() {}
        Ok(self)
    }
    /// A JSON number comes as a map too, with one key and its digits.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self, A::Error> {
        let mut keys = BTreeSet::new();
        while let Some((key, Whole)) = map.next_entry::<String, Whole>()? {
            if !keys.insert(key) {
                return Err(A::Error::custom("a key that is there twice"));
            }
        }
        Ok(self)
    }
}

/// Before materializing a YAML tree with aliases, count each expanded
/// value, including keys. Charge for containers and empty scalars too, so
/// a nested sequence of references cannot expand for free.
struct YamlBudget(usize);

impl YamlBudget {
    fn charge<E: serde::de::Error>(&mut self, bytes: usize) -> std::result::Result<(), E> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .ok_or_else(|| E::custom("settings too large"))?;
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for &mut YamlBudget {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, from: D) -> std::result::Result<(), D::Error> {
        self.charge(size_of::<serde_norway::Value>())?;
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &mut YamlBudget {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("settings within the expansion limit")
    }
    fn visit_unit<E>(self) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<(), E> {
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, text: &str) -> std::result::Result<(), E> {
        self.charge(text.len())
    }
    fn visit_enum<A: serde::de::EnumAccess<'de>>(
        self,
        data: A,
    ) -> std::result::Result<(), A::Error> {
        use serde::de::VariantAccess;
        // A local YAML tag and its value both contribute to the tree.
        let ((), contents) = data.variant_seed(&mut *self)?;
        contents.newtype_variant_seed(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> std::result::Result<(), A::Error> {
        while list.next_element_seed(&mut *self)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
        while map.next_key_seed(&mut *self)?.is_some() {
            map.next_value_seed(&mut *self)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Blockers(BTreeSet<&'static str>);

impl Blockers {
    fn when(&mut self, blocked: bool, name: &'static str) {
        if blocked {
            self.0.insert(name);
        }
    }

    /// A file that holds an object.
    fn json<T: DeserializeOwned>(
        &mut self,
        dir: &File,
        name: &str,
        unreadable: &'static str,
    ) -> Result<Option<T>> {
        let value = self.any(dir, name, unreadable)?;
        Ok(value.map(|Object(value)| value))
    }

    /// A file that is there but damaged anywhere is never treated as absent.
    fn any<T: DeserializeOwned>(
        &mut self,
        dir: &File,
        name: &str,
        unreadable: &'static str,
    ) -> Result<Option<T>> {
        let Some(bytes) = self.bytes(dir, name, unreadable)? else {
            return Ok(None);
        };
        let whole = serde_json::from_slice::<Whole>(&bytes);
        let parsed = whole.and_then(|_| serde_json::from_slice(&bytes)).ok();
        self.when(parsed.is_none(), unreadable);
        Ok(parsed)
    }

    /// A file that cannot be read is a blocker next to the others. It does not
    /// hide them behind an error.
    fn bytes(
        &mut self,
        dir: &File,
        name: &str,
        unreadable: &'static str,
    ) -> Result<Option<Vec<u8>>> {
        match fetch(dir, name.as_ref()) {
            // Without the right to read it, or over the size limit.
            Err(Error::Storage | Error::Invalid) => {
                self.when(true, unreadable);
                Ok(None)
            }
            other => other,
        }
    }
}

/// An absolute path without links, as its open parent and its file name.
fn beside(path: &Path) -> Result<(PathBuf, File, String)> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::NonCanonical);
    };
    let name = name.to_str().ok_or(Error::NonCanonical)?.to_owned();
    Ok((parent.to_owned(), directory(parent)?, name))
}

fn directory(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return Err(Error::NonCanonical);
    }
    if path.canonicalize().map_err(|_| Error::MissingDirectory)? != path {
        return Err(Error::NonCanonical);
    }
    Ok(File::open(path)?)
}

/// `copy` holds `state/`, `bus/` and `config.yaml` of the stopped or idle
/// incumbent. `rooms` is achan's own runtime file. `out` must not exist yet.
pub fn export(copy: &Path, rooms: &Path, out: &Path) -> Result<Export> {
    let source = directory(copy)?;
    if source.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(Error::Isolation);
    }
    let (_, own, own_name) = beside(rooms)?;
    let (target_path, target, target_name) = beside(out)?;
    if target_path.starts_with(copy) {
        return Err(Error::Isolation);
    }
    if !absent(&target, &target_name) {
        return Err(Error::Conflict);
    }
    let bytes = fetch(&own, own_name.as_ref())?.ok_or(Error::Recording)?;
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Recording)?;
    let config = Runtime::parse(Some(bytes))?;
    let (checkpoint, mut found) = read(&source, &config, &raw)?;
    if let Some(checkpoint) = checkpoint {
        create(&target, &target_name, &encode(&checkpoint)?)?;
        found.written = true;
    }
    Ok(found)
}

fn read(source: &File, config: &Runtime, raw: &Value) -> Result<(Option<Checkpoint>, Export)> {
    let below = |dir: &File, path: &str| descend(dir.try_clone()?, Path::new(path), false);
    let state = below(source, "state")?.ok_or(Error::MissingDirectory)?;
    let bus = below(source, "bus")?.ok_or(Error::MissingDirectory)?;
    let mut blockers = Blockers::default();
    let mut found = Export {
        rooms: config.rooms.len(),
        ..Export::default()
    };

    // Settings. Without them nothing below can be compared.
    let settings = blockers
        .bytes(source, "config.yaml", "settings_unreadable")?
        .and_then(|bytes| {
            if bytes.contains(&b'&') && bytes.contains(&b'*') {
                YamlBudget(crate::storage::LIMIT as usize)
                    .deserialize(serde_norway::Deserializer::from_slice(&bytes))
                    .ok()?;
            }
            // As a YAML value, because `null` and `~` are one key.
            serde_norway::from_slice::<serde_norway::Value>(&bytes).ok()?;
            serde_norway::from_slice::<Settings>(&bytes).ok()
        });
    blockers.when(settings.is_none(), "settings_unreadable");
    let slot = match &config.schedule {
        Schedule::Daily { at } => Some(at),
        Schedule::Interval { .. } => None,
    };
    blockers.when(
        settings
            .as_ref()
            .is_some_and(|s| match (&config.schedule, &s.schedule) {
                (Schedule::Daily { at }, Some(daily)) => *at != daily.time,
                (Schedule::Interval { seconds }, None) => {
                    *seconds != s.poll_interval_seconds.max(INTERVAL_MIN)
                }
                _ => true,
            }),
        "schedule_difference",
    );
    blockers.when(
        settings.as_ref().is_some_and(|s| s.files.enabled),
        "file_saving_on",
    );

    // Work that is not finished has no equal in a checkpoint.
    let files: Files = blockers
        .json(&state, "files.json", "files_unreadable")?
        .unwrap_or_default();
    blockers.when(
        files.pending.values().any(|list| !list.is_empty())
            || !files.pending_aliases.is_empty()
            || !files.dropped.is_empty(),
        "file_pending",
    );
    if let Some(sending) = below(&state, "send-inflight")? {
        blockers.when(!empty(&sending)?, "send_in_flight");
    }

    // The last finished cycle is the only clock.
    let (cycles, heartbeat): (Option<Cycles>, Option<Heartbeat>) = match below(&bus, "status")? {
        Some(status) => (
            blockers.json(&status, "last-cycle.json", "cycle_unreadable")?,
            blockers.json(&status, "relay.json", "cycle_unreadable")?,
        ),
        None => (None, None),
    };
    let cycles = cycles.filter(|c| {
        blockers.when(c.schema != "kakao-cycle/v1", "cycle_unreadable");
        c.schema == "kakao-cycle/v1"
    });
    let (ended, news) = cycles.map_or((None, None), |c| {
        let ended = c.last_ended.0;
        let news = c.last_with_news.map(|Object(news)| news);
        // The incumbent copies an entry with news in full. A quiet cycle
        // keeps the previous one, if any.
        let agrees = if ended.has_news() {
            news.as_ref() == Some(&ended)
        } else {
            news.as_ref()
                .is_none_or(|n| n.has_news() && n.cycle_id != ended.cycle_id)
        };
        blockers.when(!agrees, "cycle_unreadable");
        (Some(ended), news.map(|n| n.finished_at))
    });
    // The incumbent keeps its interval's start in memory only, and a manual
    // cycle does not move it. So no file tells when the next cycle is due.
    let manual = ended.as_ref().is_some_and(|c| c.kind == Kind::Manual);
    blockers.when(slot.is_none() && manual, "cycle_manual");
    // A cycle that stopped early may have left rooms unread.
    let end = |end| ended.as_ref().is_some_and(|c| c.outcome == end);
    blockers.when(end(End::Blocked), "cycle_blocked");
    blockers.when(end(End::Paused), "cycle_paused");
    let nights: Option<Vec<Object<Night>>> =
        blockers.any(&state, "cycle-history.json", "cycle_unreadable")?;
    for Object(night) in nights.iter().flatten() {
        // The night belongs to the KST start date even across midnight.
        // Counts and duration include earlier attempts, only the outcome
        // and end time come from the final scheduled attempt.
        let disagrees = ended.as_ref().is_some_and(|c| {
            c.kind == Kind::Scheduled
                && c.started_at.get(..10) == Some(night.date.as_str())
                && c.finished_at == night.finished_at
                && c.outcome != night.outcome
        });
        blockers.when(night.duration_seconds < 0 || disagrees, "cycle_unreadable");
    }
    let finished = ended.map(|c| c.finished_at);
    let at = finished
        .as_deref()
        .and_then(|s| crate::bus::timestamp(s).ok())
        .filter(|at| at.timestamp() > 0);
    blockers.when(finished.is_some() && at.is_none(), "cycle_unreadable");
    blockers.when(finished.is_none(), "cycle_missing");
    let nights = nights
        .into_iter()
        .flatten()
        .map(|Object(night)| night.finished_at);
    let status = heartbeat.map(|h| [h.last_cycle_started, h.last_cycle_finished]);
    let status = status.into_iter().flatten().flatten();
    for other in nights.chain(news).chain(status) {
        let other = crate::bus::timestamp(&other).ok();
        blockers.when(other.is_none(), "cycle_unreadable");
        blockers.when(at.is_some() && other > at, "cycle_stale");
    }
    let day = at.map(|at| at.date_naive());

    // Daily markers say nothing about an interval.
    let claimed = match slot {
        Some(slot) => claimed(&state, &mut blockers)?.map(|date| format!("{date}T{slot}:00+09:00")),
        None => None,
    };
    let daily = claimed
        .map(|slot| crate::bus::timestamp(&slot).map_err(|_| Error::Clock))
        .transpose()?;
    blockers.when(at.is_some() && at < daily, "cycle_unfinished");

    // Rooms, in the order of achan's own configuration.
    let registry: Option<Listed> = match below(&bus, "rooms")? {
        Some(rooms) => blockers.json(&rooms, "rooms.json", "rooms_unreadable")?,
        None => None,
    };
    blockers.when(registry.is_none(), "rooms_unreadable");
    let rooms = match (&settings, &registry) {
        (Some(settings), Some(registry)) => carry(
            config,
            raw,
            &settings.chats,
            &registry.rooms,
            &mut blockers,
            &mut found,
        )?,
        _ => Vec::new(),
    };

    // Known messages. Both relays keep the newest first.
    let history: Option<History> = blockers.json(&state, "dedupe.json", "history_unreadable")?;
    blockers.when(history.is_none(), "history_unreadable");
    let mut unknown = Map::new();
    let mut dedupe = RelayState::default();
    if let Some(history) = history {
        let named = |name: &String| config.rooms.iter().any(|r| &r.name == name);
        blockers.when(!history.resume.is_empty(), "resume_pending");
        blockers.when(
            history.origins.iter().any(|(k, v)| named(k) && k != v),
            "room_renamed",
        );
        found.retries_left_out = history.retry.values().map(Vec::len).sum();
        for (name, mut ring) in history.rings {
            if !named(&name) {
                found.rooms_left_out += usize::from(!ring.is_empty());
                continue;
            }
            let hash = |id: &String| {
                id.len() == 64 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            };
            blockers.when(
                !ring.iter().all(hash) || ring.iter().collect::<BTreeSet<_>>().len() < ring.len(),
                "history_unreadable",
            );
            found.messages_left_out += ring.len().saturating_sub(HISTORY);
            ring.truncate(HISTORY);
            found.remembered_messages += ring.len();
            dedupe.rings.insert(name, ring);
        }
        for (name, water) in history.high_water {
            if !named(&name) {
                continue;
            }
            let newest = crate::bus::timestamp(&water).ok();
            blockers.when(newest.is_none(), "history_unreadable");
            blockers.when(at.is_some() && newest > at, "cycle_unfinished");
            dedupe.high_water.insert(name, water);
        }
        keep(&mut unknown, "dedupe.json", history.extra);
    }

    // Failures of rooms that are still collected.
    let failing: Failing = blockers
        .json(&state, "rooms-failing.json", "failures_unreadable")?
        .unwrap_or_default();
    let (mut failures, mut failure_cycles) = (BTreeMap::new(), BTreeMap::new());
    for (slug, Object(failed)) in failing.rooms {
        if failed.count == 0 || !config.rooms.iter().any(|r| r.managed && r.slug == slug) {
            continue;
        }
        if !failed.cycle.is_empty() {
            // A daily cycle is a date, any other one its start in nanoseconds.
            let (known, late) = if slot.is_some() {
                let date = date(&failed.cycle);
                (date.is_some(), day.is_some() && date > day)
            } else {
                let started = nanos(&failed.cycle);
                (
                    started.is_some(),
                    at.is_some_and(|at| started > Some(at.timestamp())),
                )
            };
            blockers.when(!known, "failures_unreadable");
            blockers.when(late, "cycle_unfinished");
            failure_cycles.insert(slug.clone(), failed.cycle);
        }
        failures.insert(slug, failed.count);
    }
    found.failed_rooms = failures.len();
    keep(&mut unknown, "rooms-failing.json", failing.extra);

    let sends = sends(&bus, &mut blockers, &mut found)?;
    let paused = regular(&state, "paused".as_ref())?;
    found.unknown_fields += unknown
        .values()
        .map(|fields| fields.as_object().map_or(0, Map::len))
        .sum::<usize>();
    found.blockers = blockers.0.into_iter().collect();
    let Some(at) = at.filter(|_| found.blockers.is_empty()) else {
        return Ok((None, found));
    };

    let ms = |at: i64| u64::try_from(at).map_err(|_| Error::Clock);
    let daily = daily.map(|t| ms(t.timestamp_millis())).transpose()?;
    // The incumbent counts an interval from the end of a scheduled cycle.
    let last = ms(at.timestamp_millis())?;
    let interval = slot.is_none().then_some(last);
    let mut extra = Map::new();
    if !unknown.is_empty() {
        extra.insert("incumbent".into(), unknown.into());
    }
    let checkpoint = Checkpoint {
        schema: "achan-relay-checkpoint/v1".into(),
        protocol: "kakao-relay/v1".into(),
        rooms,
        claims: serde_json::from_value(json!({
            "paused":paused, "last_ms":daily.or(interval).unwrap_or(0),
            "daily_ms":daily, "interval_ms":interval, "blocks":0
        }))
        .map_err(|_| Error::Checkpoint)?,
        last_tick_ms: last,
        last_cycle_finished: finished,
        // The incumbent counts no cycles. The gate only needs a number that
        // rises with each one, and its end time in seconds does. It keeps no
        // count of messages or content differences.
        counts: Counts {
            cycles: ms(at.timestamp())?,
            ..Counts::default()
        },
        dedupe,
        dates: BTreeMap::new(),
        failures,
        failure_cycles,
        file_claims: None,
        sends,
        extra,
    };
    // The same questions the takeover asks later.
    bounded(&checkpoint.dedupe)?;
    checkpoint.progress(config, 0)?;
    if !checkpoint.maps(config) {
        return Err(Error::Checkpoint);
    }
    Ok((Some(checkpoint), found))
}

fn keep(unknown: &mut Map<String, Value>, file: &str, extra: Map<String, Value>) {
    if !extra.is_empty() {
        unknown.insert(file.into(), extra.into());
    }
}

fn date(text: &str) -> Option<chrono::NaiveDate> {
    let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    (date.to_string() == text).then_some(date)
}

/// Whole seconds. The end of a cycle is not known any closer.
fn nanos(text: &str) -> Option<i64> {
    let at = text.parse::<i64>().ok().filter(|at| *at > 0)?;
    (at.to_string() == text).then_some(at / 1_000_000_000)
}

/// The newest claimed day. A marker is one exact name; copies and backups
/// beside it say nothing.
fn claimed(state: &File, blockers: &mut Blockers) -> Result<Option<chrono::NaiveDate>> {
    let mut newest = None;
    for name in entries(state)? {
        let day = if name == CLAIMED_LAST {
            let text = blockers.bytes(state, &name, "claim_unreadable")?;
            let text = text.unwrap_or_default();
            let day = str::from_utf8(&text).ok().and_then(|s| date(s.trim()));
            blockers.when(day.is_none(), "claim_unreadable");
            day
        } else {
            let day = name.strip_prefix(CLAIMED_DAY).and_then(date);
            if day.is_some() {
                // The name is the claim, and an empty file is one too. Only a
                // plain file counts, and damage in it is not passed over.
                let text = blockers.bytes(state, &name, "claim_unreadable")?;
                let text = text.unwrap_or_default();
                blockers.when(str::from_utf8(&text).is_err(), "claim_unreadable");
            }
            day
        };
        newest = newest.max(day);
    }
    Ok(newest)
}

/// achan's rooms with what the incumbent knows about each, or the reason why
/// the two do not name the same room.
fn carry(
    config: &Runtime,
    raw: &Value,
    chats: &[Chat],
    listed: &[Entry],
    blockers: &mut Blockers,
    found: &mut Export,
) -> Result<Vec<Value>> {
    let known = |name: &String| config.rooms.iter().any(|r| &r.name == name);
    blockers.when(
        chats
            .iter()
            .any(|c| (c.enabled || c.send_allowed) && !known(&c.name)),
        "room_unlisted",
    );
    let raw = raw["rooms"].as_array().ok_or(Error::Recording)?;
    let mut rooms = Vec::new();
    for (room, raw) in config.rooms.iter().zip(raw) {
        let mut chats = chats.iter().filter(|c| c.name == room.name);
        let mut entries = listed.iter().filter(|e| e.name == room.name);
        let (chat, entry) = (chats.next(), entries.next());
        blockers.when(
            chats.next().is_some()
                || entries.next().is_some()
                || entry.is_some_and(|e| e.ambiguous),
            "room_ambiguous",
        );
        let used = room.managed || room.send_allowed;
        blockers.when(used && (chat.is_none() || entry.is_none()), "room_missing");
        blockers.when(
            chat.is_some_and(|c| {
                c.enabled != room.managed
                    || c.send_allowed != room.send_allowed
                    || c.priority != room.priority
            }) || entry.is_some_and(|e| {
                e.slug != room.slug || e.chat_id.as_ref().is_some_and(|id| id != &room.chat_id)
            }) || listed
                .iter()
                .any(|e| e.slug == room.slug && e.name != room.name),
            "room_difference",
        );
        let mut raw = raw.as_object().ok_or(Error::Recording)?.clone();
        let extras = [chat.map(|c| &c.extra), entry.map(|e| &e.extra)];
        for (key, value) in extras.into_iter().flatten().flatten() {
            match raw.get(key) {
                Some(own) => blockers.when(own != value, "room_difference"),
                None => {
                    raw.insert(key.clone(), value.clone());
                    found.unknown_fields += 1;
                }
            }
        }
        rooms.push(raw.into());
    }
    Ok(rooms)
}

/// Finished v1 requests by ID. Only a confirmed send is done here. The gate
/// looks for the completion file of any other one itself.
fn sends(
    bus: &File,
    blockers: &mut Blockers,
    found: &mut Export,
) -> Result<BTreeMap<String, String>> {
    let folder = |path: &str| descend(bus.try_clone()?, Path::new(path), false);
    if let Some(pending) = folder("outbox/pending")? {
        let waiting = names(&pending)?;
        found.requests_pending = waiting.iter().filter(|n| n.ends_with(".json")).count();
    }
    let mut sends = BTreeMap::new();
    let Some(done) = folder("outbox/done")? else {
        return Ok(sends);
    };
    for name in names(&done)? {
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let record: Option<Finished> = blockers.json(&done, &name, "request_unreadable")?;
        // The takeover accepts nothing else as the evidence of a v1 send.
        let timed = |Object(sent): &Object<Outcome>| {
            let at = sent.sent_at.as_deref();
            at.is_none_or(|at| crate::bus::timestamp(at).is_ok())
        };
        let record = record.filter(|r| {
            r.schema == "kakao-send/v1" && r.id == id && r.result.as_ref().is_none_or(timed)
        });
        blockers.when(record.is_none(), "request_unreadable");
        let confirmed = record.is_some_and(|r| r.result.is_some_and(|Object(sent)| sent.ok));
        found.sends_unconfirmed += usize::from(!confirmed);
        let status = if confirmed { "done" } else { "unconfirmed" };
        sends.insert(id.to_owned(), status.to_owned());
    }
    found.requests_done = sends.len();
    Ok(sends)
}
