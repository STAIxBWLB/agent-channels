//! Rehearse a relay takeover and its rollback in one marked, synthetic root.
//! Every step can be repeated after an interruption. Sending is forced off
//! first and no step here can turn it on again.
use super::*;
use crate::{
    session::Lock,
    storage::{descend, discard, fetch, names, relocate},
};
use achan_core::delivery::queue::{QUEUE, Status as Sent, completion};
use serde_json::Map;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{ErrorKind, Write},
    path::PathBuf,
};

const MARKER: &[u8] = b"achan-rehearsal/v1\n";
const JOURNAL: &str = "takeover.json";
const CONFIG: &str = "legacy/config.json";
const CHECKPOINT: &str = "legacy/checkpoint.json";
const HELD: &str = "legacy/held";
/// Requests taken out of the runnable queue and not yet recorded in HELD.
const CLAIMED: &str = "legacy/claimed";
const PENDING: &str = "relay/bus/outbox/pending";
const DONE: &str = "relay/bus/outbox/done";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Legacy,
    Achan,
}

impl Role {
    fn other(self) -> Self {
        match self {
            Self::Legacy => Self::Achan,
            Self::Achan => Self::Legacy,
        }
    }
}

/// Observed facts only. A definition never proves that a process stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub loaded: bool,
    pub running: bool,
    pub driver_active: bool,
    pub sending: bool,
    pub always_respawns: bool,
    pub trusted: bool,
}

impl Status {
    fn quiet(self) -> bool {
        !self.loaded && !self.running && !self.driver_active
    }
}

/// The rehearsal has one implementation, FakeManager. A manager for a real
/// machine needs its own approval and is not part of this crate.
pub trait ServiceManager {
    fn status(&self, role: Role) -> Result<Status>;
    fn unload(&mut self, role: Role) -> Result<()>;
    fn stop(&mut self, role: Role) -> Result<()>;
    fn start(&mut self, role: Role) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Respawn {
    Never,
    WhileLoaded,
    Always,
}

#[derive(Serialize, Deserialize)]
struct Service {
    program: String,
    sha256: String,
    respawn: Respawn,
    loaded: bool,
    running: bool,
    driver_active: bool,
    sending: bool,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct Services {
    schema: String,
    legacy: Service,
    achan: Service,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Services {
    fn load(root: &Path) -> Result<Self> {
        let services: Self = load(&root.join("services.json"))?.ok_or(Error::Untrusted)?;
        if services.schema != "achan-fake-services/v1" {
            return Err(Error::Untrusted);
        }
        Ok(services)
    }

    fn role(&mut self, role: Role) -> &mut Service {
        match role {
            Role::Legacy => &mut self.legacy,
            Role::Achan => &mut self.achan,
        }
    }
}

/// A file-backed stand-in. It starts no process. Its old relay consumes v1
/// requests exactly when its running copy of the setting allows sending.
pub struct FakeManager {
    root: PathBuf,
    sends: usize,
}

impl FakeManager {
    pub fn open(root: &Path) -> Result<Self> {
        marked(root)?;
        Ok(Self {
            root: root.to_owned(),
            sends: 0,
        })
    }

    /// Send calls made by the old relay since this manager was opened.
    pub fn sends(&self) -> usize {
        self.sends
    }

    fn trusted(&self, service: &Service) -> bool {
        let name = &service.program;
        !name.is_empty()
            && !name.starts_with('.')
            && !name.contains(['/', '\\', ':'])
            && directory(&self.root.join("programs")).is_ok()
            && read(&self.root.join("programs").join(name))
                .ok()
                .flatten()
                .is_some_and(|bytes| sha(&bytes) == service.sha256)
    }

    /// One pass of the old relay's request loop.
    pub fn poll(&mut self) -> Result<()> {
        let services = Services::load(&self.root)?;
        if !services.legacy.running || !services.legacy.sending {
            return Ok(());
        }
        let Some(pending) = folder(&self.root, PENDING, false)? else {
            return Ok(());
        };
        let done = folder(&self.root, DONE, true)?.ok_or(Error::Isolation)?;
        for name in names(&pending)? {
            self.sends += 1;
            relocate(&pending, &done, &name)?;
        }
        Ok(())
    }
}

impl ServiceManager for FakeManager {
    fn status(&self, role: Role) -> Result<Status> {
        let mut services = Services::load(&self.root)?;
        let service = services.role(role);
        Ok(Status {
            loaded: service.loaded,
            running: service.running,
            driver_active: service.driver_active,
            sending: service.sending,
            always_respawns: service.respawn == Respawn::Always,
            trusted: self.trusted(service),
        })
    }

    fn unload(&mut self, role: Role) -> Result<()> {
        let mut services = Services::load(&self.root)?;
        services.role(role).loaded = false;
        store(&self.root.join("services.json"), &services)
    }

    fn stop(&mut self, role: Role) -> Result<()> {
        let mut services = Services::load(&self.root)?;
        let service = services.role(role);
        let returns = match service.respawn {
            Respawn::Never => false,
            Respawn::WhileLoaded => service.loaded,
            Respawn::Always => true,
        };
        if service.running && !returns {
            service.running = false;
            service.sending = false;
            service.driver_active = false;
        }
        let stopped = !service.running;
        store(&self.root.join("services.json"), &services)?;
        if role == Role::Legacy && stopped {
            match fs::remove_file(self.root.join("relay/local/incumbent.running")) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(Error::Storage),
                _ => {}
            }
        }
        Ok(())
    }

    fn start(&mut self, role: Role) -> Result<()> {
        if !self.status(role.other())?.quiet() {
            return Err(Error::Incumbent);
        }
        let status = self.status(role)?;
        if !status.trusted {
            return Err(Error::Untrusted);
        }
        if status.always_respawns {
            return Err(Error::Incumbent);
        }
        if status.running {
            return Ok(());
        }
        let relay = self.root.join("relay");
        let sending = match role {
            Role::Legacy => {
                let sending = send_setting(&self.root)?;
                store(&relay.join("local/incumbent.running"), &json!({}))?;
                sending
            }
            Role::Achan => {
                // Exclusive startup: both directory locks, the exact binding
                // and an imported state that is still paused.
                let session = Session::acquire(&relay)?;
                let mut config = Runtime::load(&relay)?;
                let state = Progress::load(&relay, &mut config)?;
                session.verify_binding()?;
                if !state.claims.paused {
                    return Err(Error::Blocked);
                }
                false
            }
        };
        let mut services = Services::load(&self.root)?;
        let service = services.role(role);
        service.loaded = true;
        service.running = true;
        service.driver_active = true;
        service.sending = sending;
        store(&self.root.join("services.json"), &services)?;
        self.poll()
    }
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Counts {
    cycles: u64,
    messages: u64,
    content_differences: u64,
}

/// The old relay's state. Unknown top-level and room fields survive both ways.
/// Unknown nested evidence is refused, never dropped.
#[derive(Clone, Serialize, Deserialize)]
struct Checkpoint {
    schema: String,
    protocol: String,
    rooms: Vec<Value>,
    claims: Claims,
    last_tick_ms: u64,
    last_cycle_finished: Option<String>,
    counts: Counts,
    dedupe: RelayState,
    dates: BTreeMap<String, BTreeMap<String, String>>,
    failures: BTreeMap<String, u32>,
    failure_cycles: BTreeMap<String, String>,
    file_claims: Option<Value>,
    sends: BTreeMap<String, String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Checkpoint {
    fn load(root: &Path) -> Result<(Self, String)> {
        let bytes = read(&root.join(CHECKPOINT))?.ok_or(Error::Checkpoint)?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint)?;
        let parsed: Self = serde_json::from_value(raw.clone()).map_err(|_| Error::Checkpoint)?;
        if parsed.schema != "achan-relay-checkpoint/v1" || json!(parsed) != raw {
            return Err(Error::Checkpoint);
        }
        Ok((parsed, sha(&bytes)))
    }

    fn maps(&self, config: &Runtime) -> bool {
        self.rooms.len() == config.rooms.len()
            && config.rooms.iter().zip(&self.rooms).all(|(room, saved)| {
                json!(room)
                    .as_object()
                    .is_some_and(|known| known.iter().all(|(k, v)| saved.get(k) == Some(v)))
            })
    }

    fn progress(&self, config: &Runtime, pending_files: usize) -> Result<Progress> {
        let managed = |slug: &String| config.rooms.iter().any(|r| r.managed && &r.slug == slug);
        if self.failures.iter().any(|(s, n)| *n == 0 || !managed(s))
            || self
                .failure_cycles
                .keys()
                .any(|s| !self.failures.contains_key(s))
            || self
                .last_cycle_finished
                .as_deref()
                .is_some_and(|s| crate::bus::timestamp(s).is_err())
            || self
                .dedupe
                .high_water
                .values()
                .any(|s| crate::bus::timestamp(s).is_err())
        {
            return Err(Error::Checkpoint);
        }
        let mut state = Progress {
            config: config.key()?,
            file_ledger: self.file_claims.is_some(),
            last_tick_ms: self.last_tick_ms,
            claims: self.claims.clone(),
            dedupe: self.dedupe.clone(),
            dates: self.dates.clone(),
            failures: self.failures.clone(),
            failure_cycles: self.failure_cycles.clone(),
            health: Health {
                state: "paused".into(),
                last_cycle_finished: self.last_cycle_finished.clone(),
                cycles: self.counts.cycles,
                messages: self.counts.messages,
                content_differences: self.counts.content_differences,
                failed_rooms: self.failures.len(),
                pending_files,
                ..Health::default()
            },
            ..Progress::default()
        };
        state.claims.paused = true;
        state
            .claims
            .scheduled(&config.schedule, self.last_tick_ms)
            .map_err(|_| Error::Checkpoint)?;
        if self.last_tick_ms > 0 {
            state.heartbeat(&config.schedule, self.last_tick_ms)?;
        }
        Ok(state)
    }

    fn advanced(&self, state: &Progress, paused: bool, files: Option<Value>) -> Self {
        let mut claims = state.claims.clone();
        claims.paused = paused;
        Self {
            claims,
            last_tick_ms: state.last_tick_ms,
            last_cycle_finished: state.health.last_cycle_finished.clone(),
            counts: Counts {
                cycles: state.health.cycles,
                messages: state.health.messages,
                content_differences: state.health.content_differences,
            },
            dedupe: state.dedupe.clone(),
            dates: state.dates.clone(),
            failures: state.failures.clone(),
            failure_cycles: state.failure_cycles.clone(),
            file_claims: files,
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Legacy,
    TakingOver,
    Active,
    RollingBack,
    Held,
    RolledBack,
}

/// The newest state this round is known to have reached. Pause and heartbeat
/// changes are left out, because they carry no evidence.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Floor {
    tick: u64,
    cycles: u64,
    revision: u64,
    pending: bool,
    /// Messages, cursor and file claims. Only a collection changes them.
    work: String,
    /// Schedule claims, failures and rooms.
    control: String,
}

impl Floor {
    fn new(state: &Progress, files: Option<&Value>) -> Result<Self> {
        let mut claims = state.claims.clone();
        claims.paused = false;
        Ok(Self {
            tick: state.last_tick_ms,
            cycles: state.health.cycles,
            revision: state.revision.unwrap_or_default(),
            pending: state.pending.is_some(),
            work: digest(&(
                &state.dedupe,
                &state.dates,
                &state.pending,
                state.health.messages,
                state.health.content_differences,
                files,
            ))?,
            control: digest(&(
                claims,
                &state.failures,
                &state.failure_cycles,
                &state.overrides,
            ))?,
        })
    }

    fn of(saved: &Checkpoint, config: &Runtime) -> Result<Self> {
        let claims = saved.file_claims.as_ref().map(files::normal).transpose()?;
        Self::new(&saved.progress(config, 0)?, claims.as_ref())
    }

    fn behind(&self, state: &Self) -> bool {
        state.tick < self.tick || state.cycles < self.cycles || state.revision < self.revision
    }

    // Changed evidence needs a counter that moved with it. A pinned batch is
    // newer than the same cycle without one.
    fn reached(&self, state: &Self) -> bool {
        let cycle = state.cycles > self.cycles || state.pending && !self.pending;
        let moved = cycle || state.tick > self.tick || state.revision > self.revision;
        !self.behind(state)
            && (cycle || state.work == self.work)
            && (moved || state.control == self.control)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    phase: Phase,
    /// The pause setting to restore, taken from the newest owner.
    paused: bool,
    /// The import pauses the new owner. Its pause counts only after a run.
    collected: bool,
    imported: Option<(String, Checkpoint)>,
    /// This round's import finished, so a missing relay state is a loss.
    written: bool,
    /// This round's export finished, so the old checkpoint is the newest.
    exported: bool,
    floor: Option<Floor>,
    /// Digest of the relay state that a finished rollback already exported.
    retired: Option<String>,
    /// Why the last rollback stopped in Held.
    reason: Option<String>,
}

const REASONS: [&str; 14] = [
    "checkpoint",
    "checkpoint_changed",
    "file_evidence",
    "forward_state",
    "incompatible_protocol",
    "older_checkpoint",
    "older_forward_state",
    "relay_config",
    "room_changes",
    "room_mapping",
    "sending_on",
    "unfinished_publication",
    "unfinished_rollback",
    "held",
];

impl Journal {
    fn load(root: &Path) -> Result<Self> {
        let journal = load(&root.join(JOURNAL))?.unwrap_or(Self {
            schema: "achan-takeover/v1".into(),
            phase: Phase::Legacy,
            paused: true,
            collected: false,
            imported: None,
            written: false,
            exported: false,
            floor: None,
            retired: None,
            reason: None,
        });
        if journal.schema != "achan-takeover/v1" {
            return Err(Error::Checkpoint);
        }
        Ok(journal)
    }

    fn enter(&mut self, root: &Path, phase: Phase) -> Result<()> {
        self.phase = phase;
        store(&root.join(JOURNAL), self)
    }

    // Whether relay state is present that no finished rollback exported. It
    // cannot tell whether this round lost its state. See must_export.
    fn unretired(&self, root: &Path) -> Result<bool> {
        Ok(read(&root.join("relay/local/progress.json"))?
            .is_some_and(|bytes| self.retired.as_ref() != Some(&sha(&bytes))))
    }

    // Decided by what this round did. Before the import finished, achan never
    // started, so only state from another hand needs a look.
    fn must_export(&self, root: &Path) -> Result<bool> {
        Ok(!self.exported && (self.written || self.unretired(root)?))
    }
}

/// Counts, compatibility and blockers. No names, IDs, paths or content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Preview {
    pub phase: Phase,
    pub compatible: bool,
    pub blockers: Vec<&'static str>,
    pub rooms: usize,
    pub remembered_messages: usize,
    pub retries: usize,
    pub failed_rooms: usize,
    pub files_pending: usize,
    pub requests_pending: usize,
    pub requests_done: usize,
    pub requests_held: usize,
    pub sends_uncertain: usize,
    pub unknown_fields: usize,
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn directory(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        Ok(())
    } else {
        Err(Error::Isolation)
    }
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read(path)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint))
        .transpose()
}

// Replace a whole file. A leftover temporary file from a crash is reused.
fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or(Error::Isolation)?;
    directory(dir)?;
    read(path)?;
    let temp = path.with_extension("rehearsal-tmp");
    read(&temp)?;
    let mut file = File::create(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temp, path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn store(path: &Path, value: &impl Serialize) -> Result<()> {
    replace(path, &encode(value)?)
}

fn marked(root: &Path) -> Result<()> {
    if root.canonicalize().map_err(|_| Error::MissingDirectory)? != root {
        return Err(Error::NonCanonical);
    }
    if read(&root.join(".achan-rehearsal"))?.as_deref() != Some(MARKER) {
        return Err(Error::Marker);
    }
    for dir in [
        "legacy",
        HELD,
        "programs",
        "relay",
        "relay/local",
        "relay/bus",
    ] {
        directory(&root.join(dir))?;
    }
    Ok(())
}

fn lock(root: &Path) -> Result<Lock> {
    marked(root)?;
    Lock::acquire(File::open(root)?)
}

/// A directory inside the rehearsal, reached without following any link.
fn folder(root: &Path, path: &str, create: bool) -> Result<Option<File>> {
    descend(File::open(root)?, Path::new(path), create)
}

fn requests(root: &Path, path: &str) -> Result<Vec<String>> {
    folder(root, path, false)?.map_or(Ok(Vec::new()), |dir| names(&dir))
}

fn setting(root: &Path) -> Result<Map<String, Value>> {
    let config: Map<String, Value> = load(&root.join(CONFIG))?.ok_or(Error::Forbidden)?;
    if !config.get("send_enabled").is_some_and(Value::is_boolean) {
        return Err(Error::Forbidden);
    }
    Ok(config)
}

fn send_setting(root: &Path) -> Result<bool> {
    Ok(setting(root)?["send_enabled"] == true)
}

fn force_off(root: &Path) -> Result<()> {
    let mut config = setting(root)?;
    if config["send_enabled"] != false {
        config.insert("send_enabled".into(), false.into());
        store(&root.join(CONFIG), &config)?;
    }
    if send_setting(root)? {
        return Err(Error::Forbidden);
    }
    Ok(())
}

// Another program may replace a request at any moment. Take each entry out of
// the runnable queue first, then record the bytes that were taken.
fn hold(root: &Path) -> Result<()> {
    hold_checked(root, &mut || Ok(()))
}

fn hold_checked(root: &Path, taken: &mut impl FnMut() -> Result<()>) -> Result<()> {
    let claimed = folder(root, CLAIMED, true)?.ok_or(Error::Isolation)?;
    // An interrupted pass left these behind. Finish them before the same
    // name can be taken again.
    for name in names(&claimed)? {
        record(root, &claimed, &name)?;
    }
    let Some(pending) = folder(root, PENDING, false)? else {
        return Ok(());
    };
    for name in names(&pending)? {
        relocate(&pending, &claimed, &name)?;
        taken()?;
        record(root, &claimed, &name)?;
    }
    Ok(())
}

fn record(root: &Path, claimed: &File, name: &str) -> Result<()> {
    let bytes = fetch(claimed, name.as_ref())?.ok_or(Error::Conflict)?;
    // A reused name with other content is separate evidence.
    let target = root.join(HELD).join(format!(
        "{}.json",
        sha(&[name.as_bytes(), b"\0", &bytes].concat())
    ));
    let content = std::str::from_utf8(&bytes).map_or_else(|_| json!(bytes), |s| json!(s));
    let record = encode(&json!({"name":name, "sha256":sha(&bytes), "content":content}))?;
    match read(&target)? {
        Some(saved) if saved == record => {}
        Some(_) => return Err(Error::Conflict),
        None => replace(&target, &record)?,
    }
    discard(claimed, name)
}

fn halt(manager: &mut impl ServiceManager, role: Role) -> Result<()> {
    manager.unload(role)?;
    manager.stop(role)?;
    if manager.status(role)?.quiet() {
        Ok(())
    } else {
        Err(Error::Incumbent)
    }
}

// Sends that may have happened: an old marker without a done record, or a
// verified attempt without a final result. Other evidence is refused.
fn uncertain(root: &Path, sends: &BTreeMap<String, String>) -> Result<usize> {
    let done = requests(root, DONE)?;
    let mut count = sends
        .iter()
        .filter(|(id, state)| *state != "done" && !done.contains(&format!("{id}.json")))
        .count();
    let Some(local) = folder(root, &format!("relay/local/{QUEUE}"), false)? else {
        return Ok(count);
    };
    for name in names(&local)? {
        if let Some(id) = name.strip_suffix(".result.json")
            && fetch(&local, format!("{id}.in-flight").as_ref())?.is_none()
        {
            return Err(Error::Checkpoint);
        }
        let Some(id) = name.strip_suffix(".in-flight") else {
            continue;
        };
        let marker = fetch(&local, name.as_ref())?.ok_or(Error::Conflict)?;
        let Some(result) = fetch(&local, format!("{id}.result.json").as_ref())? else {
            count += 1;
            continue;
        };
        let fingerprint = std::str::from_utf8(&marker).map_err(|_| Error::Checkpoint)?;
        let is = |status| completion(id, fingerprint, status).is_ok_and(|v| v == result);
        if is(Sent::Uncertain) {
            count += 1;
        } else if !is(Sent::Confirmed) && !is(Sent::Refused) {
            return Err(Error::Checkpoint);
        }
    }
    Ok(count)
}

fn manifest(root: &Path) -> Result<Vec<u8>> {
    let Some(dir) = folder(root, "relay/bus/media", false)? else {
        return Ok(Vec::new());
    };
    Ok(fetch(&dir, "captured.jsonl".as_ref())?.unwrap_or_default())
}

// Whether either relay could start from this checkpoint.
fn usable(root: &Path, saved: &Checkpoint, config: &Runtime) -> Vec<&'static str> {
    let mut found = Vec::new();
    if saved.protocol != "kakao-relay/v1" {
        found.push("incompatible_protocol");
    }
    if manifest(root)
        .and_then(|bytes| files::inspect(saved.file_claims.as_ref(), &bytes))
        .is_err()
    {
        found.push("file_evidence");
    }
    if !saved.maps(config) {
        found.push("room_mapping");
    }
    if saved.progress(config, 0).is_err() {
        found.push("checkpoint");
    }
    found
}

// The old relay may have moved on since the export, but never backwards.
fn restartable(root: &Path, journal: &Journal) -> std::result::Result<(), &'static str> {
    let config = Runtime::load(&root.join("relay")).map_err(|_| "relay_config")?;
    let (saved, _) = Checkpoint::load(root).map_err(|_| "checkpoint")?;
    if let Some(reason) = usable(root, &saved, &config).first() {
        return Err(reason);
    }
    let found = Floor::of(&saved, &config).map_err(|_| "checkpoint")?;
    let reached = match (&journal.floor, &journal.imported) {
        (Some(known), _) => known.reached(&found),
        (None, Some((_, pinned))) => Floor::of(pinned, &config)
            .map_err(|_| "checkpoint")?
            .reached(&found),
        (None, None) => true,
    };
    if reached {
        Ok(())
    } else {
        Err("older_checkpoint")
    }
}

/// Read-only. Takes no lock and creates no binding, journal or directory.
pub fn preview(root: &Path, manager: &impl ServiceManager) -> Result<Preview> {
    marked(root)?;
    let relay = root.join("relay");
    let journal = Journal::load(root)?;
    let mut blockers = Vec::new();
    let mut block = |name| {
        if !blockers.contains(&name) {
            blockers.push(name);
        }
    };
    match (manager.status(Role::Legacy), manager.status(Role::Achan)) {
        (Ok(legacy), Ok(achan)) => {
            if !legacy.quiet() && !achan.quiet() {
                block("dual_ownership");
            }
            if legacy.always_respawns || achan.always_respawns {
                block("respawn");
            }
            if !legacy.trusted || !achan.trusted {
                block("untrusted_program");
            }
        }
        _ => block("service_definitions"),
    }
    if send_setting(root).is_err() {
        block("send_setting");
    }
    let config = Runtime::load(&relay);
    if config.is_err() {
        block("relay_config");
    }
    match Session::inspect_import(&relay) {
        Ok(()) => {}
        Err(Error::Marker) => block("relay_marker"),
        Err(_) => block("relay_binding"),
    }
    let before = matches!(journal.phase, Phase::Legacy | Phase::RolledBack);
    if before && journal.unretired(root)? || read(&relay.join("local/snapshot.sha256"))?.is_some() {
        block("relay_state_present");
    }
    // The phase alone would hide why a rollback stopped.
    let reason = match journal.phase {
        Phase::Held => Some(journal.reason.as_deref().unwrap_or("held")),
        Phase::RollingBack => Some("unfinished_rollback"),
        _ => None,
    };
    if let Some(reason) = reason {
        block(REASONS.into_iter().find(|r| *r == reason).unwrap_or("held"));
    }
    let mut result = Preview {
        phase: journal.phase,
        compatible: false,
        blockers: Vec::new(),
        rooms: 0,
        remembered_messages: 0,
        retries: 0,
        failed_rooms: 0,
        files_pending: 0,
        requests_pending: requests(root, PENDING)?.len(),
        requests_done: requests(root, DONE)?.len(),
        requests_held: requests(root, HELD)?
            .iter()
            .filter(|name| name.ends_with(".json"))
            .count()
            + requests(root, CLAIMED)?.len(),
        sends_uncertain: 0,
        unknown_fields: 0,
    };
    match Checkpoint::load(root) {
        Err(_) => block("checkpoint"),
        Ok((saved, _)) => {
            result.rooms = saved.rooms.len();
            result.remembered_messages = saved.dedupe.rings.values().map(Vec::len).sum();
            result.retries = saved.dedupe.retry.values().map(Vec::len).sum();
            result.failed_rooms = saved.failures.len();
            match uncertain(root, &saved.sends) {
                Ok(count) => result.sends_uncertain = count,
                Err(_) => block("send_evidence"),
            }
            result.unknown_fields = saved.extra.len();
            result.compatible = true;
            if let Ok(pending) = files::inspect(saved.file_claims.as_ref(), &manifest(root)?) {
                result.files_pending = pending;
            }
            if before
                && saved.file_claims.is_none()
                && read(&relay.join("local/file-claims.json"))?.is_some()
            {
                block("relay_state_present");
            }
            if let Ok(config) = &config {
                usable(root, &saved, config)
                    .into_iter()
                    .for_each(&mut block);
            }
        }
    }
    result.compatible &= blockers.is_empty();
    result.blockers = blockers;
    Ok(result)
}

fn import(root: &Path, journal: &mut Journal) -> Result<()> {
    let (_, saved) = journal.imported.clone().ok_or(Error::Checkpoint)?;
    let relay = root.join("relay");
    let session = Session::acquire_import(&relay)?;
    let config = Runtime::load(&relay)?;
    let pending = files::inspect(saved.file_claims.as_ref(), &manifest(root)?)?;
    let state = saved.progress(&config, pending)?;
    let bytes = encode(&("achan-relay-progress/v2", digest(&state)?, &state))?;
    let current = session.output(&relay.join("local/progress.json"))?;
    let same = current.as_ref() == Some(&bytes);
    if journal.written {
        // Finished before. Anything else now is a loss or another hand.
        return if same { Ok(()) } else { Err(Error::Conflict) };
    }
    if !same && current.is_some_and(|b| journal.retired.as_ref() != Some(&sha(&b))) {
        return Err(Error::Conflict);
    }
    journal.floor = Some(Floor::of(&saved, &config)?);
    journal.enter(root, Phase::TakingOver)?;
    let mut guard = || Ok(());
    if let Some(claims) = &saved.file_claims {
        files::import(&session, claims, &mut guard)?;
    }
    session.put(
        &session.local().join("dedupe.json"),
        &encode(&state.dedupe)?,
        false,
        &mut guard,
    )?;
    // The state is last. Without it the relay refuses to start.
    state.save(&session, &mut guard)?;
    journal.written = true;
    journal.enter(root, Phase::TakingOver)
}

/// Move ownership to a paused achan relay. Never starts a collection.
pub fn takeover(root: &Path, manager: &mut impl ServiceManager) -> Result<Preview> {
    takeover_checked(root, manager, &mut |_| Ok(()))
}

fn takeover_checked(
    root: &Path,
    manager: &mut impl ServiceManager,
    step: &mut impl FnMut(&str) -> Result<()>,
) -> Result<Preview> {
    let _lock = lock(root)?;
    let mut journal = Journal::load(root)?;
    match journal.phase {
        Phase::Legacy | Phase::RolledBack => {
            if !preview(root, manager)?.compatible {
                return Err(Error::Blocked);
            }
            journal.imported = None;
            journal.collected = false;
            journal.written = false;
            journal.exported = false;
            journal.floor = None;
            journal.enter(root, Phase::TakingOver)?;
        }
        Phase::TakingOver => {}
        _ => return Err(Error::Conflict),
    }
    step("journal")?;
    force_off(root)?;
    step("sending_off")?;
    halt(manager, Role::Legacy)?;
    step("legacy_stopped")?;
    if !manager.status(Role::Achan)?.quiet() {
        // Only an interrupted final step leaves the new owner running.
        if journal.imported.is_none() {
            return Err(Error::Incumbent);
        }
        halt(manager, Role::Achan)?;
    }
    hold(root)?;
    step("requests_held")?;
    // The old relay may have worked since the preview. Read its final state.
    if !preview(root, manager)?.compatible {
        return Err(Error::Blocked);
    }
    let (saved, hash) = Checkpoint::load(root)?;
    match &journal.imported {
        Some((pinned, _)) if *pinned != hash => return Err(Error::Conflict),
        Some(_) => {}
        None => {
            journal.paused = saved.claims.paused;
            journal.imported = Some((hash, saved));
            journal.enter(root, Phase::TakingOver)?;
        }
    }
    step("checkpoint_pinned")?;
    import(root, &mut journal)?;
    step("imported")?;
    manager.start(Role::Achan)?;
    step("achan_started")?;
    journal.enter(root, Phase::Active)?;
    step("active")?;
    preview(root, manager)
}

/// One explicit collection-only run by the new owner.
pub fn collect(root: &Path, manager: &impl ServiceManager) -> Result<Health> {
    let _lock = lock(root)?;
    let mut journal = Journal::load(root)?;
    if journal.phase != Phase::Active
        || !manager.status(Role::Achan)?.running
        || !manager.status(Role::Legacy)?.quiet()
        || send_setting(root)?
    {
        return Err(Error::Blocked);
    }
    // Never build on older evidence, and never record it as the newest.
    let known = journal.floor.as_ref().ok_or(Error::Checkpoint)?;
    if !known.reached(&reading(root)?) {
        return Err(Error::Checkpoint);
    }
    if !journal.collected {
        journal.collected = true;
        journal.enter(root, Phase::Active)?;
    }
    let relay = root.join("relay");
    run(&relay, RelayAction::Resume)?;
    let result = run(&relay, RelayAction::Run);
    // A failed run can also have saved new state.
    if let Ok(found) = reading(root)
        && !journal.floor.as_ref().is_some_and(|f| f.behind(&found))
    {
        journal.floor = Some(found);
        journal.enter(root, Phase::Active)?;
    }
    result
}

fn reading(root: &Path) -> Result<Floor> {
    let state = forward(root)?;
    Floor::new(&state, ledger(root, &state)?.as_ref())
}

fn forward(root: &Path) -> Result<Progress> {
    let relay = root.join("relay");
    let mut config = Runtime::load(&relay)?;
    Progress::load(&relay, &mut config)
}

fn ledger(root: &Path, state: &Progress) -> Result<Option<Value>> {
    if !state.file_ledger {
        return Ok(None);
    }
    let bytes = read(&root.join("relay/local/file-claims.json"))?.ok_or(Error::Checkpoint)?;
    files::export(&bytes).map(Some)
}

// Everything that has no exact old form blocks the export.
fn translate(root: &Path, journal: &Journal) -> std::result::Result<Checkpoint, &'static str> {
    let (pinned, base) = journal.imported.as_ref().ok_or("checkpoint")?;
    if !matches!(read(&root.join("relay/local/progress.json")), Ok(Some(_))) {
        return Err("forward_state");
    }
    let state = forward(root).map_err(|_| "forward_state")?;
    if state.pending.is_some() {
        return Err("unfinished_publication");
    }
    if !state.overrides.is_empty() {
        return Err("room_changes");
    }
    let older = base.dedupe.high_water.iter().any(|(room, water)| {
        let at = |s: &String| crate::bus::timestamp(s).ok();
        state.dedupe.high_water.get(room).and_then(at) < at(water)
    });
    if older || state.last_tick_ms < base.last_tick_ms {
        return Err("older_forward_state");
    }
    let claims = ledger(root, &state).map_err(|_| "file_evidence")?;
    manifest(root)
        .and_then(|bytes| files::inspect(claims.as_ref(), &bytes))
        .map_err(|_| "file_evidence")?;
    // A readable state can still be an older one put back.
    let found = Floor::new(&state, claims.as_ref()).map_err(|_| "forward_state")?;
    let known = journal.floor.as_ref().ok_or("forward_state")?;
    if !known.reached(&found) || !journal.written && *known != found {
        return Err("forward_state");
    }
    let next = base.advanced(&state, journal.paused, claims);
    // Someone else's change to the old checkpoint is never overwritten.
    let (current, hash) = Checkpoint::load(root).map_err(|_| "checkpoint")?;
    if hash != *pinned && json!(current) != json!(next) {
        return Err("checkpoint_changed");
    }
    Ok(next)
}

fn stay_held(
    root: &Path,
    manager: &impl ServiceManager,
    journal: &mut Journal,
    reason: &str,
) -> Result<Preview> {
    journal.reason = Some(reason.into());
    journal.enter(root, Phase::Held)?;
    preview(root, manager)
}

/// Return to the old relay in collection-only mode. If its state cannot be
/// brought up to date safely, both services stay stopped with sending off.
pub fn rollback(root: &Path, manager: &mut impl ServiceManager) -> Result<Preview> {
    rollback_checked(root, manager, &mut |_| Ok(()))
}

fn rollback_checked(
    root: &Path,
    manager: &mut impl ServiceManager,
    step: &mut impl FnMut(&str) -> Result<()>,
) -> Result<Preview> {
    let _lock = lock(root)?;
    let mut journal = Journal::load(root)?;
    journal.reason = None;
    match journal.phase {
        Phase::Legacy | Phase::RolledBack => return Err(Error::Conflict),
        Phase::Active => {
            // An unreadable state is held below. Pause is the safe default.
            let paused = forward(root).map_or(true, |state| state.claims.paused);
            journal.paused = paused && (journal.collected || journal.paused);
            journal.enter(root, Phase::RollingBack)?;
        }
        _ => journal.enter(root, Phase::RollingBack)?,
    }
    step("journal")?;
    force_off(root)?;
    step("sending_off")?;
    let relay = root.join("relay");
    if manager.status(Role::Achan)?.running {
        // A damaged state cannot record the pause. Stopping still follows.
        let _ = run(&relay, RelayAction::Pause);
    }
    step("achan_paused")?;
    halt(manager, Role::Achan)?;
    halt(manager, Role::Legacy)?;
    // A stopped service does not prove that its last writer finished. Own the
    // same locks as every session until the old relay is running again. The
    // binding is not needed, so damaged state can still be held.
    let mut owned = Vec::new();
    for path in ["relay/local", "relay/bus"] {
        let dir = folder(root, path, false)?.ok_or(Error::Isolation)?;
        owned.push(Lock::acquire(dir)?);
    }
    step("both_stopped")?;
    hold(root)?;
    step("requests_held")?;
    if journal.must_export(root)? {
        match translate(root, &journal) {
            Ok(next) => {
                store(&root.join(CHECKPOINT), &next)?;
                // From here the old checkpoint is the newest state. A repeat
                // must not compare it with this export once it advances.
                journal.exported = true;
                // The checkpoint has no room revision of its own.
                journal.floor = Some(Floor::of(&next, &Runtime::load(&relay)?)?);
                journal.retired =
                    read(&relay.join("local/progress.json"))?.map(|bytes| sha(&bytes));
                journal.enter(root, Phase::RollingBack)?;
            }
            Err(reason) => return stay_held(root, manager, &mut journal, reason),
        }
        step("checkpoint_exported")?;
    }
    if let Err(reason) = restartable(root, &journal) {
        return stay_held(root, manager, &mut journal, reason);
    }
    // Verify with everything stopped, immediately before the restart.
    force_off(root)?;
    step("verified_off")?;
    manager.start(Role::Legacy)?;
    if send_setting(root)? || manager.status(Role::Legacy)?.sending {
        halt(manager, Role::Legacy)?;
        force_off(root)?;
        stay_held(root, manager, &mut journal, "sending_on")?;
        return Err(Error::Forbidden);
    }
    step("legacy_started")?;
    hold(root)?;
    step("late_requests_held")?;
    journal.enter(root, Phase::RolledBack)?;
    step("rolled_back")?;
    preview(root, manager)
}

#[cfg(test)]
#[path = "../tests/rollback.rs"]
mod tests;
