//! Explicit, bounded replay. A tick carries a clock independent of the
//! driver's observation. The session lock covers the complete input stream.
use crate::{
    Clock, Driver, Error, FakeDriver, Observation, RelayState, Result, Session, Target,
    messages::{self, Row},
    schedule::{Claims, Schedule},
    storage::{digest, encode, read},
};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayAction {
    Doctor,
    Status,
    Once,
    Run,
    Pause,
    Resume,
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
    pub failed_rooms: usize,
    pub truncated: usize,
    pub schedule_due: bool,
    pub pending: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Room {
    name: String,
    chat_id: String,
    slug: String,
    managed: bool,
    send_allowed: bool,
    priority: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    schema: String,
    rooms: Vec<Room>,
    schedule: Schedule,
    ticks: Vec<Tick>,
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
}

fn time(ms: u64) -> Result<String> {
    let utc = DateTime::from_timestamp_millis(ms.try_into().map_err(|_| Error::Clock)?)
        .filter(|t| t.timestamp() > 0)
        .ok_or(Error::Clock)?;
    Ok(utc
        .with_timezone(&FixedOffset::east_opt(9 * 3600).unwrap())
        .to_rfc3339_opts(SecondsFormat::Secs, false))
}

impl Runtime {
    fn managed_rooms(&self) -> Vec<(usize, &Room)> {
        let mut rooms: Vec<_> = self
            .rooms
            .iter()
            .enumerate()
            .filter(|(_, r)| r.managed)
            .collect();
        rooms.sort_by_key(|(_, room)| match room.priority.as_str() {
            "high" => 0,
            "medium" => 1,
            _ => 2,
        });
        rooms
    }

    fn load(root: &Path) -> Result<Self> {
        let bytes = read(&root.join("local/runtime.json"))?.ok_or(Error::Recording)?;
        let config: Self = serde_json::from_slice(&bytes).map_err(|_| Error::Recording)?;
        if !bytes.trim_ascii_start().starts_with(b"{")
            || config.schema != "achan-relay-runtime/v1"
            || !(1..=512).contains(&config.ticks.len())
            || !(1..=32).contains(&config.rooms.len())
        {
            return Err(Error::Recording);
        }
        config.schedule.validate()?;
        let (mut names, mut ids, mut slugs) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for r in &config.rooms {
            if [&r.name, &r.chat_id, &r.slug]
                .iter()
                .any(|s| s.is_empty() || s.trim() != s.as_str() || s.chars().any(char::is_control))
                || r.name.len() > 256
                || r.chat_id.len() > 128
                || r.slug.len() > 64
                || !r
                    .slug
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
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
        for tick in &config.ticks {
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
                if !config
                    .rooms
                    .iter()
                    .any(|r| r.managed && r.slug == scan.slug)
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
    for (_, room) in config.managed_rooms() {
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

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct Intent {
    at_ms: u64,
    manual: bool,
    digest: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prior_retry: BTreeMap<String, Vec<String>>,
}

// Commit the retry set and the exact batch identity together BEFORE any
// output. A single atomic replacement after publication advances the claim,
// ring, watermarks and heartbeat. Restart replays only that same batch.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
struct Progress {
    config: String,
    last_tick_ms: u64,
    claims: Claims,
    health: Health,
    dedupe: RelayState,
    pending: Option<Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked: Option<Error>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    failures: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    failure_cycles: BTreeMap<String, String>,
    // Kept out of the legacy dedupe mirror. At most one day per retained ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    dates: BTreeMap<String, BTreeMap<String, String>>,
    // The ID authenticates neither the expansion nor its original preview bytes.
    // Only rows at the watermark can be recaptured after ring eviction.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    expansions: BTreeMap<String, BTreeSet<String>>,
}

impl Progress {
    fn load(root: &Path, config: &Runtime) -> Result<Self> {
        let key = digest(&(&config.rooms, &config.schedule))?;
        let local = root.join("local");
        if read(&local.join("snapshot.sha256"))?.is_some() {
            return Err(Error::Conflict);
        }
        let Some(bytes) = read(&local.join("progress.json"))? else {
            if fs::read_dir(root.join("bus"))?.next().is_some()
                || read(&local.join("dedupe.json"))?.is_some()
            {
                return Err(Error::Checkpoint);
            }
            return Ok(Self {
                config: key,
                ..Self::default()
            });
        };
        let (version, checksum, state): (String, String, Self) =
            serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint)?;
        if version != "achan-relay-progress/v1"
            || digest(&state)? != checksum
            || state.health.send_enabled
            || state.health.failed_rooms > config.rooms.len()
            || state.failures.iter().any(|(slug, count)| {
                *count == 0 || !config.rooms.iter().any(|r| r.managed && &r.slug == slug)
            })
            || (!state.failures.is_empty() && state.failures.len() != state.health.failed_rooms)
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
        Ok(state)
    }
    fn save(&self, session: &Session, guard: &mut impl FnMut() -> Result<()>) -> Result<()> {
        let bytes = encode(&("achan-relay-progress/v1", digest(self)?, self))?;
        session.put(&session.local().join("progress.json"), &bytes, false, guard)
    }
    fn update_failures(
        &mut self,
        config: &Runtime,
        tick: &Tick,
        manual: bool,
        failed: &[String],
    ) -> Result<()> {
        let cycle = match config.schedule {
            Schedule::Daily { .. } => crate::schedule::kst(tick.at_ms)?.date().to_string(),
            Schedule::Interval { .. } => tick.at_ms.to_string(),
        };
        self.failures.retain(|slug, _| {
            config
                .rooms
                .iter()
                .any(|room| room.managed && &room.slug == slug)
        });
        for (_, room) in config.managed_rooms() {
            let slug = &room.slug;
            if manual && !tick.scans.iter().any(|scan| &scan.slug == slug) {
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

    fn heartbeat(&mut self, schedule: &Schedule, at: u64) -> Result<()> {
        self.health.paused = self.claims.paused;
        self.health.state = if self.claims.paused {
            "paused"
        } else {
            "running"
        }
        .into();
        self.health.heartbeat_at = time(at)?;
        self.health.schedule_due = self.claims.scheduled(schedule, at)?;
        self.health.pending = self.pending.is_some();
        Ok(())
    }
    fn finish(&self, session: &Session, guard: &mut impl FnMut() -> Result<()>) -> Result<()> {
        let h = &self.health;
        let failing: Vec<_> = self
            .failures
            .iter()
            .map(|(slug, count)| json!({"slug":slug, "count":count}))
            .collect();
        let status = json!({"state":h.state,"heartbeat_at":h.heartbeat_at,
            "last_cycle_finished":h.last_cycle_finished, "schedule_due":h.schedule_due,
            "kakao":{"ready":h.ready},"send_enabled":false,
            "rooms_failing":failing,
            "truncated_last_cycle":h.truncated});
        session.put(
            &session.bus().join("status/relay.json"),
            &encode(&status)?,
            false,
            guard,
        )?;
        self.save(session, guard)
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
            state.last_tick_ms = at;
            state.heartbeat(schedule, at)?;
            state.finish(session, &mut || Ok(()))?;
            return Ok(state.health.clone());
        }

        let selection = match preflight(self.config, tick, clock, driver) {
            Ok(s) => s,
            Err((reason, failed)) => {
                let mut blocked = state.clone();
                // A recovery recheck can update health, never the pinned
                // intent, retry deadline or a later paused heartbeat.
                if !manual && state.pending.is_none() {
                    blocked.claims.blocked(at)?;
                }
                blocked.last_tick_ms = blocked.last_tick_ms.max(at);
                blocked.blocked = Some(reason);
                blocked.update_failures(self.config, tick, manual, &failed)?;
                blocked.health.ready = false;
                blocked.heartbeat(schedule, blocked.last_tick_ms)?;
                blocked.finish(session, &mut || Ok(()))?;
                *state = blocked;
                return Err(reason);
            }
        };
        let captured = time(at)?;
        // Stage suppressed IDs with the completed cycle only. A pending
        // replay must still normalize against the original ring.
        let mut next = state.clone();
        if let Some(intent) = &state.pending {
            // Pending hashes are dateless. Replaying with those exceptions
            // could admit older rows absent from the original batch.
            next.dedupe.retry.clone_from(&intent.prior_retry);
        }
        let mut batch = Vec::new();
        let mut truncated = 0;
        // Preserve the config-order fingerprint of existing pending batches.
        let mut ranges = vec![0..0; self.config.rooms.len()];
        for (index, room) in self.config.managed_rooms() {
            let rows = &tick.scan(room)?.rows;
            let (events, gap) = messages::normalize(
                &room.name,
                &room.slug,
                &captured,
                rows,
                &mut next.dedupe,
                state.dates.get(&room.name),
            )?;
            truncated += usize::from(gap);
            let start = batch.len();
            batch.extend(events.into_iter().map(|event| (room, event)));
            ranges[index] = start..batch.len();
        }
        let fingerprint = digest(
            &ranges
                .into_iter()
                .flatten()
                .map(|i| &batch[i].1.envelope)
                .collect::<Vec<_>>(),
        )?;
        let mut guard = || selection.check(clock);
        if let Some(pending) = &state.pending {
            if pending.at_ms != at || pending.digest != fingerprint {
                return Err(Error::Conflict);
            }
            // Clear the pinned retries only as each publication succeeds.
            next.dedupe.retry.clone_from(&state.dedupe.retry);
        } else {
            let mut intent = state.clone();
            intent.pending = Some(Intent {
                at_ms: at,
                manual,
                digest: fingerprint,
                prior_retry: state.dedupe.retry.clone(),
            });
            intent.health.pending = true;
            for (room, event) in &batch {
                messages::record(&mut intent.dedupe, &room.name, event, false)?;
            }
            intent.save(session, &mut guard)?;
        }

        let rooms = json!({"updated_at":captured,"rooms":self.config.rooms});
        session.put(
            &session.bus().join("rooms/rooms.json"),
            &encode(&rooms)?,
            false,
            &mut guard,
        )?;
        let mut added = 0;
        for (room, event) in &batch {
            let path = session
                .bus()
                .join("messages")
                .join(&room.slug)
                .join(&event.day)
                .join(&event.name);
            let filed =
                session.put_message(&path, event, state.expansions.get(&room.name), &mut guard)?;
            let previous = next.dedupe.high_water.get(&room.name).cloned();
            messages::record(&mut next.dedupe, &room.name, event, true)?;
            let mark = &next.dedupe.high_water[&room.name];
            if previous.as_ref() != Some(mark) {
                next.expansions.remove(&room.name);
            }
            if filed {
                added += 1;
                if mark == &event.sent_at
                    && let Some(preview) = &event.expanded_from
                {
                    next.expansions
                        .entry(room.name.clone())
                        .or_default()
                        .insert(digest(&(preview, &event.envelope))?);
                }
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
                .or_insert_with(|| event.day.clone());
        }
        for (room, dates) in &mut next.dates {
            dates.retain(|hash, _| {
                next.dedupe
                    .rings
                    .get(room)
                    .is_some_and(|ring| ring.contains(hash))
            });
        }
        // The intent, not the derived dedupe mirror, governs recovery.
        session.put(
            &session.local().join("dedupe.json"),
            &encode(&next.dedupe)?,
            false,
            &mut guard,
        )?;
        next.pending = None;
        next.claims.claim(schedule, at, manual)?;
        next.last_tick_ms = next.last_tick_ms.max(at);
        next.health.ready = true;
        next.blocked = None;
        next.update_failures(self.config, tick, manual, &[])?;
        next.health.truncated = truncated;
        next.health.last_cycle_finished = Some(captured);
        next.health.cycles = next.health.cycles.checked_add(1).ok_or(Error::Checkpoint)?;
        next.health.messages = next
            .health
            .messages
            .checked_add(added)
            .ok_or(Error::Checkpoint)?;
        next.heartbeat(schedule, next.last_tick_ms)?;
        next.finish(session, &mut guard)?;
        *state = next;
        Ok(state.health.clone())
    }
}

/// Only the marked synthetic recording is accepted. Run is finite and
/// consumes remaining ticks. Once consumes a single manual tick.
pub fn run(root: &Path, action: RelayAction) -> Result<Health> {
    use RelayAction::*;
    Session::inspect_only(root)?;
    let read_only = matches!(action, Doctor | Status);
    let session = if read_only {
        None
    } else {
        Some(Session::acquire(root)?)
    };
    let config = Runtime::load(root)?;
    let mut state = Progress::load(root, &config)?;
    let start = config
        .ticks
        .partition_point(|t| t.at_ms <= state.last_tick_ms);
    let upcoming = config.ticks.get(start);
    // Paused heartbeats can advance beyond an unfinished tick. Recover
    // that exact tick first, without replaying ticks skipped during pause.
    let pending = state
        .pending
        .as_ref()
        .map(|intent| {
            config
                .ticks
                .iter()
                .find(|t| t.at_ms == intent.at_ms)
                .ok_or(Error::Conflict)
        })
        .transpose()?;
    let initial = if state.last_tick_ms == 0 {
        config.ticks[0].at_ms
    } else {
        state.last_tick_ms
    };
    state.heartbeat(&config.schedule, initial)?;
    let Some(session) = session else {
        if action == Doctor {
            let tick = pending
                .or(upcoming)
                .unwrap_or_else(|| config.ticks.last().unwrap());
            preflight(&config, tick, &mut tick.clock(), &mut Frames(&config, tick))
                .map_err(|(reason, _)| reason)?;
            state.health.ready = true;
        }
        return Ok(state.health);
    };
    if matches!(action, Pause | Resume) {
        state.claims.paused = action == Pause;
        state.heartbeat(&config.schedule, initial)?;
        state.save(&session, &mut || Ok(()))?;
        state.finish(&session, &mut || Ok(()))?;
        return Ok(state.health);
    }
    // Never replace an unfinished scheduled batch with a manual one.
    if action == Once && state.pending.as_ref().is_some_and(|p| !p.manual) {
        return Err(if state.claims.paused {
            Error::Paused
        } else {
            Error::RetryLater
        });
    }
    if pending.is_none() && upcoming.is_none() && action == Once {
        return Err(Error::Exhausted);
    }
    if state.last_tick_ms == 0 && state.pending.is_none() {
        state.save(&session, &mut || Ok(()))?;
    }
    let retry = pending.filter(|_| !state.claims.paused || action == Once);
    let ticks = config.ticks[start..]
        .iter()
        .filter(|tick| retry.is_none_or(|t| tick.at_ms > t.at_ms));
    for tick in retry.into_iter().chain(ticks) {
        let result = Relay {
            session: &session,
            config: &config,
            tick,
            state: &mut state,
            manual: action == Once,
        }
        .cycle(&mut tick.clock(), &mut Frames(&config, tick));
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
    // Old checkpoints saved only the failure count. Do not turn an
    // exhausted recording into successful collection after a restart.
    if !state.claims.paused && (state.blocked.is_some() || state.health.failed_rooms > 0) {
        return Err(state.blocked.unwrap_or(Error::Driver));
    }
    Ok(state.health)
}
