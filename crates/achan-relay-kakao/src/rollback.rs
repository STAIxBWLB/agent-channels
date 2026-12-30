//! Rehearse a relay takeover and its rollback in one marked, synthetic root.
//! One gate decides every change of owner. It keeps a record of the newest
//! evidence and lets no owner start or collect on anything older. Every step
//! can be repeated after an interruption. No step here turns sending on.
use super::*;
use crate::{
    messages::HISTORY,
    session::{Lock, Opened},
    storage::{descend, discard, empty, fetch, listing, names, place, relocate, same},
};
use achan_core::delivery::queue::{QUEUE, Status as Sent, completion, valid_id};
use serde_json::Map;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[path = "export.rs"]
mod export;
pub use export::{Export, export};

#[path = "service.rs"]
mod service;
#[cfg(any(test, feature = "live"))]
pub(crate) use service::hashed;
#[cfg(target_os = "macos")]
pub use service::host::Host;
pub use service::{BoundManager, Machine, Process};

const MARKER: &[u8] = b"achan-rehearsal/v1\n";
const JOURNAL: &str = "takeover.json";
const CONFIG: &str = "legacy/config.json";
/// The switch of achan's verified queue. Without the file it cannot send.
const SWITCH: &str = "relay/local/queue.json";
const CHECKPOINT: &str = "legacy/checkpoint.json";
const SERVICES: &str = "services.json";
const HELD: &str = "legacy/held";
/// Requests taken out of the runnable queue and not yet recorded in HELD.
const CLAIMED: &str = "legacy/claimed";
const PENDING: &str = "relay/bus/outbox/pending";
const DONE: &str = "relay/bus/outbox/done";
const PROGRESS: &str = "relay/local/progress.json";
const LEDGER: &str = "relay/local/file-claims.json";
const RUNNING: &str = "relay/local/incumbent.running";
const LOCAL: &str = "relay/local";
const BUS: &str = "relay/bus";
const MANIFEST: &str = "relay/bus/media/captured.jsonl";
const PUBLISHED: &str = "relay/bus/status/relay.json";

/// The relay's part of a reading, in this order. Achan publishes before it
/// saves its state, so a cycle that ends in between cannot look lost.
const RELAY_FILES: [&str; 7] = [
    PUBLISHED,
    PROGRESS,
    LEDGER,
    MANIFEST,
    "relay/local/runtime.json",
    "relay/local/snapshot.sha256",
    "relay/local/dedupe.json",
];

/// The opened rehearsal. Everything below it is reached one component at a
/// time without following links, and written through exclusive staging files.
struct Root {
    path: PathBuf,
    dir: File,
    /// The relay's own directories. They are opened once with the root, and
    /// everything below them is reached through these.
    relay: Opened,
}

impl Root {
    fn open(path: &Path) -> Result<Self> {
        Self::open_as(path, None)
    }

    /// The path may lead to another directory than the one a manager opened.
    fn open_as(path: &Path, expected: Option<&File>) -> Result<Self> {
        if path.canonicalize().map_err(|_| Error::MissingDirectory)? != path {
            return Err(Error::NonCanonical);
        }
        let dir = File::open(path)?;
        if let Some(expected) = expected
            && !same(expected, &dir)?
        {
            return Err(Error::Isolation);
        }
        let below =
            |path: &str| descend(dir.try_clone()?, Path::new(path), false)?.ok_or(Error::Isolation);
        let root = Self {
            path: path.to_owned(),
            relay: Opened {
                root: below("relay")?,
                local: below(LOCAL)?,
                bus: below(BUS)?,
            },
            dir,
        };
        if root.read(".achan-rehearsal")?.as_deref() != Some(MARKER) {
            return Err(Error::Marker);
        }
        for dir in ["legacy/held", "programs"] {
            root.folder(dir, false)?.ok_or(Error::Isolation)?;
        }
        Ok(root)
    }

    fn lock(&self) -> Result<Lock> {
        Lock::acquire(self.dir.try_clone()?)
    }

    /// The relay itself is started by path. It must still lead here.
    fn unmoved(&self) -> Result<()> {
        Self::open_as(&self.path, Some(&self.dir)).map(|_| ())
    }

    /// Only to compare where it leads. Its content is read through `relay`.
    fn relay_path(&self) -> PathBuf {
        self.path.join("relay")
    }

    fn relay_locks(&self) -> Result<[Lock; 2]> {
        Ok([
            Lock::acquire(self.relay.local.try_clone()?)?,
            Lock::acquire(self.relay.bus.try_clone()?)?,
        ])
    }

    fn folder(&self, path: &str, create: bool) -> Result<Option<File>> {
        let path = Path::new(path);
        for (name, dir) in [(LOCAL, &self.relay.local), (BUS, &self.relay.bus)] {
            if let Ok(rest) = path.strip_prefix(name) {
                return descend(dir.try_clone()?, rest, create);
            }
        }
        descend(self.dir.try_clone()?, path, create)
    }

    fn names(&self, path: &str) -> Result<Vec<String>> {
        self.folder(path, false)?
            .map_or(Ok(Vec::new()), |dir| names(&dir))
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        self.folder(parent, false)?
            .map_or(Ok(None), |dir| fetch(&dir, name.as_ref()))
    }

    fn load<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        self.read(path)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint))
            .transpose()
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let dir = self.folder(parent, false)?.ok_or(Error::Isolation)?;
        place(&dir, name, bytes)
    }

    fn store(&self, path: &str, value: &impl Serialize) -> Result<()> {
        self.write(path, &encode(value)?)
    }

    fn setting(&self) -> Result<Map<String, Value>> {
        let config: Map<String, Value> = self.load(CONFIG)?.ok_or(Error::Forbidden)?;
        if !config.get("send_enabled").is_some_and(Value::is_boolean) {
            return Err(Error::Forbidden);
        }
        Ok(config)
    }

    fn sending(&self) -> Result<bool> {
        // Read both, so that one switch never hides damage in the other.
        let queue = self.queue_on()?;
        Ok(self.setting()?["send_enabled"] == true || queue)
    }

    fn queue(&self) -> Result<Option<Map<String, Value>>> {
        let queue: Option<Map<String, Value>> = self.load(SWITCH)?;
        if queue
            .as_ref()
            .is_some_and(|q| !q.get("enabled").is_some_and(Value::is_boolean))
        {
            return Err(Error::Forbidden);
        }
        Ok(queue)
    }

    fn queue_on(&self) -> Result<bool> {
        Ok(self.queue()?.is_some_and(|q| q["enabled"] == true))
    }

    /// Both switches are tried before the first error is returned.
    fn force_off(&self) -> Result<()> {
        let queue = self.queue_off();
        self.legacy_off().and(queue)?;
        if self.sending()? {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    fn queue_off(&self) -> Result<()> {
        if let Some(mut queue) = self.queue()?
            && queue["enabled"] != false
        {
            queue.insert("enabled".into(), false.into());
            self.store(SWITCH, &queue)?;
        }
        Ok(())
    }

    fn legacy_off(&self) -> Result<()> {
        let mut config = self.setting()?;
        if config["send_enabled"] != false {
            config.insert("send_enabled".into(), false.into());
            self.store(CONFIG, &config)?;
        }
        Ok(())
    }

    // Another program may replace a request at any moment. Take each entry
    // out of the runnable queue first, then record the bytes that were taken.
    fn hold(&self, taken: &mut impl FnMut() -> Result<()>) -> Result<()> {
        let claimed = self.folder(CLAIMED, true)?.ok_or(Error::Isolation)?;
        // An interrupted pass left these behind. Finish them before the same
        // name can be taken again.
        for name in names(&claimed)? {
            self.keep(&claimed, &name)?;
        }
        let Some(pending) = self.folder(PENDING, false)? else {
            return Ok(());
        };
        for name in names(&pending)? {
            relocate(&pending, &claimed, &name)?;
            taken()?;
            self.keep(&claimed, &name)?;
        }
        Ok(())
    }

    fn keep(&self, claimed: &File, name: &str) -> Result<()> {
        let bytes = fetch(claimed, name.as_ref())?.ok_or(Error::Conflict)?;
        // A reused name with other content is separate evidence.
        let key = sha(&[name.as_bytes(), b"\0", &bytes].concat());
        let target = format!("{HELD}/{key}.json");
        let content = std::str::from_utf8(&bytes).map_or_else(|_| json!(bytes), |s| json!(s));
        let record = encode(&json!({"name":name, "sha256":sha(&bytes), "content":content}))?;
        match self.read(&target)? {
            Some(saved) if saved == record => {}
            Some(_) => return Err(Error::Conflict),
            None => self.write(&target, &record)?,
        }
        discard(claimed, name)
    }

    /// Everything one check may use. `ids` are the recorded v1 sends. Only a
    /// failure that can be repeated ends the reading.
    fn reading(&self, mut ids: BTreeSet<String>) -> Result<Reading> {
        let mut seen = Reading {
            checkpoint: lasting(Checkpoint::load(self))?,
            relay: RELAY_FILES.map(|path| (path, self.read(path))).into(),
            live: lasting(self.relay.marked())?,
            vacant: empty(&self.relay.bus)?,
            ..Reading::default()
        };
        if let Some((saved, _)) = &seen.checkpoint {
            ids.extend(saved.sends.keys().cloned());
        }
        if let Some((dir, files)) = seen.list(self, DONE)? {
            for id in ids {
                let name = format!("{id}.json");
                // A send that is known to be done needs no file any more.
                if !files.contains(&name) {
                    continue;
                }
                let done = lasting(fetch(&dir, name.as_ref()))?.flatten();
                let done = done.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                let fits = done.is_some_and(|v| v["schema"] == "kakao-send/v1" && v["id"] == id);
                seen.damaged |= !fits;
                if fits {
                    seen.completed.insert(id);
                }
            }
            seen.done_files = files.len();
        }
        if let Some((dir, files)) = seen.list(self, &format!("relay/local/{QUEUE}"))? {
            seen.queue(&dir, &files)?;
        }
        Ok(seen)
    }
}

/// An error that cannot be repeated leaves nothing to read. Any other one is
/// returned.
fn lasting<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if repeatable(&error) => Err(error),
        Err(_) => Ok(None),
    }
}

/// One reading of both copies and all send evidence. A check decides, counts
/// and records with this alone. What is damaged is left out and does
/// not hide the rest.
#[derive(Default)]
struct Reading {
    /// The checkpoint and its digest, if it is sound.
    checkpoint: Option<(Checkpoint, String)>,
    /// The relay's files. A failed read stays with its file until a check
    /// needs it, so it does not hide what the other files prove.
    relay: BTreeMap<&'static str, Result<Option<Vec<u8>>>>,
    /// Whether the marker names a live root, if it names one.
    live: Option<bool>,
    /// The relay's bus is empty.
    vacant: bool,
    /// Known v1 sends with a completion file that matches.
    completed: BTreeSet<String>,
    /// Verified attempts by request, resolved only by a result that matches.
    attempts: BTreeMap<String, Attempt>,
    /// Some send evidence is unreadable or does not fit.
    damaged: bool,
    done_files: usize,
}

impl Reading {
    fn file(&self, path: &str) -> Result<Option<Vec<u8>>> {
        self.relay.get(path).cloned().unwrap_or(Err(Error::Storage))
    }

    fn hashes(&self) -> Result<[Option<String>; 2]> {
        let hash = |path| Ok::<_, Error>(self.file(path)?.map(|bytes| sha(&bytes)));
        Ok([hash(PROGRESS)?, hash(LEDGER)?])
    }

    fn manifest(&self) -> Result<Vec<u8>> {
        Ok(self.file(MANIFEST)?.unwrap_or_default())
    }

    fn config(&self) -> Checked<Runtime> {
        let config = self
            .file("relay/local/runtime.json")
            .and_then(Runtime::parse)
            .map_err(because("relay_config"))?;
        // The marker and the settings must name the same kind of root. A
        // marker that names none is a condition of its own.
        if self.live.is_some_and(|live| live != config.is_live()) {
            return Err(Stop::Hold("relay_marker"));
        }
        Ok(config)
    }

    fn state(&self, config: &mut Runtime) -> Checked<Progress> {
        let file = |name: &str| self.file(&format!("{LOCAL}/{name}"));
        Progress::parse(file, || Ok(self.vacant), config).map_err(because("forward_state"))
    }

    fn list(&mut self, root: &Root, path: &str) -> Result<Option<(File, Vec<String>)>> {
        let Some(found) = lasting(root.folder(path, false))? else {
            self.damaged = true;
            return Ok(None);
        };
        let Some(dir) = found else {
            return Ok(None);
        };
        let Some((files, odd)) = lasting(listing(&dir))? else {
            self.damaged = true;
            return Ok(None);
        };
        self.damaged |= odd.is_some();
        Ok(Some((dir, files)))
    }

    fn queue(&mut self, dir: &File, files: &[String]) -> Result<()> {
        // A result without its marker.
        self.damaged |= files.iter().any(|name| {
            name.strip_suffix(".result.json")
                .is_some_and(|id| !files.contains(&format!("{id}.in-flight")))
        });
        for name in files {
            let Some(id) = name.strip_suffix(".in-flight") else {
                continue;
            };
            let marker = lasting(fetch(dir, name.as_ref()))?.flatten();
            let marker = marker.and_then(|bytes| String::from_utf8(bytes).ok());
            // The queue writes nothing else. Recorded as proof, a damaged
            // marker would keep the right one out for good.
            let Some(marker) = marker.filter(|m| valid_id(id) && fingerprint(m)) else {
                self.damaged = true;
                continue;
            };
            let mut resolved = false;
            let name = format!("{id}.result.json");
            if files.contains(&name) {
                let result = lasting(fetch(dir, name.as_ref()))?.flatten();
                let fits = |status| {
                    let expected = completion(id, &marker, status);
                    result.is_some() && expected.ok() == result
                };
                resolved = fits(Sent::Confirmed) || fits(Sent::Refused);
                self.damaged |= !resolved && !fits(Sent::Uncertain);
            }
            let attempt = Attempt { marker, resolved };
            self.attempts.insert(id.to_owned(), attempt);
        }
        Ok(())
    }

    /// Every v1 send of the checkpoint and whether it is done.
    fn sends(&self) -> impl Iterator<Item = (&String, bool)> {
        let saved = self.checkpoint.iter().flat_map(|(saved, _)| &saved.sends);
        saved.map(|(id, status)| (id, status == "done" || self.completed.contains(id)))
    }

    fn uncertain(&self) -> usize {
        let sends = self.sends().filter(|(_, done)| !done).count();
        sends + self.attempts.values().filter(|a| !a.resolved).count()
    }
}

fn fingerprint(marker: &str) -> bool {
    marker.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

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

/// FakeManager rehearses in one file and starts nothing. BoundManager reaches
/// two named services through a tool that its caller passes in. Both start a
/// relay only after `admit`.
pub trait ServiceManager {
    /// The one opened rehearsal this manager may touch. A rename or another
    /// path cannot exchange it.
    fn dir(&self) -> &File;
    fn status(&self, role: Role) -> Result<Status>;
    fn unload(&mut self, role: Role) -> Result<()>;
    fn stop(&mut self, role: Role) -> Result<()>;
    fn start(&mut self, role: Role) -> Result<()>;
    /// Which two services these are. Every later round has to name the same
    /// ones, so a wrapper passes on the answer of the manager inside.
    fn identity(&self) -> String;
}

/// What every manager checks before it starts a relay. `None` means that it
/// runs already, otherwise the answer is whether the old relay may send.
fn admit(manager: &impl ServiceManager, root: &Root, role: Role) -> Result<Option<bool>> {
    if !manager.status(role.other())?.quiet() {
        return Err(Error::Incumbent);
    }
    let status = manager.status(role)?;
    if !status.trusted {
        return Err(Error::Untrusted);
    }
    if status.always_respawns {
        return Err(Error::Incumbent);
    }
    if status.running {
        return Ok(None);
    }
    if role == Role::Legacy {
        let sending = root.sending()?;
        root.store(RUNNING, &json!({}))?;
        return Ok(Some(sending));
    }
    // Exclusive startup: both directory locks, the exact binding and an
    // imported state that is still paused.
    let (session, ()) = Session::acquire_after(&root.relay_path(), |_| Ok(()))?;
    session.owns(&root.relay)?;
    let (_, state) = session.opened()?.load()?;
    session.verify_binding()?;
    if !state.claims.paused {
        return Err(Error::Blocked);
    }
    Ok(Some(false))
}

/// The old relay has ended, so its presence keeps nobody out any more.
fn departed(root: &Root) -> Result<()> {
    if root.read(RUNNING)?.is_none() {
        return Ok(());
    }
    let local = root.folder(LOCAL, false)?.ok_or(Error::Isolation)?;
    discard(&local, "incumbent.running")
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
    fn load(root: &Root) -> Result<Self> {
        let services: Self = root.load("services.json")?.ok_or(Error::Untrusted)?;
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
    root: Root,
    sends: usize,
}

impl FakeManager {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            root: Root::open(root)?,
            sends: 0,
        })
    }

    /// Send calls made by the old relay since this manager was opened.
    pub fn sends(&self) -> usize {
        self.sends
    }

    fn trusted(&self, service: &Service) -> Result<bool> {
        let name = &service.program;
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', ':']) {
            return Ok(false);
        }
        match self.root.read(&format!("programs/{name}")) {
            Err(Error::Storage) => Err(Error::Storage),
            found => Ok(found
                .ok()
                .flatten()
                .is_some_and(|bytes| sha(&bytes) == service.sha256)),
        }
    }

    /// One pass of the old relay's request loop.
    pub fn poll(&mut self) -> Result<()> {
        let services = Services::load(&self.root)?;
        if !services.legacy.running || !services.legacy.sending {
            return Ok(());
        }
        let Some(pending) = self.root.folder(PENDING, false)? else {
            return Ok(());
        };
        let done = self.root.folder(DONE, true)?.ok_or(Error::Isolation)?;
        for name in names(&pending)? {
            self.sends += 1;
            relocate(&pending, &done, &name)?;
        }
        Ok(())
    }
}

impl ServiceManager for FakeManager {
    fn dir(&self) -> &File {
        &self.root.dir
    }

    /// No digest, so it never names a bound pair.
    fn identity(&self) -> String {
        "rehearsal".into()
    }

    fn status(&self, role: Role) -> Result<Status> {
        let mut services = Services::load(&self.root)?;
        let service = services.role(role);
        // A running achan reads its switch again for every request.
        let queue = role == Role::Achan
            && service.running
            && match self.root.queue_on() {
                Err(Error::Storage) => return Err(Error::Storage),
                on => on.unwrap_or(true),
            };
        Ok(Status {
            loaded: service.loaded,
            running: service.running,
            driver_active: service.driver_active,
            sending: service.sending || queue,
            always_respawns: service.respawn == Respawn::Always,
            trusted: self.trusted(service)?,
        })
    }

    fn unload(&mut self, role: Role) -> Result<()> {
        let mut services = Services::load(&self.root)?;
        services.role(role).loaded = false;
        self.root.store(SERVICES, &services)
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
        self.root.store(SERVICES, &services)?;
        if role == Role::Legacy && stopped {
            departed(&self.root)?;
        }
        Ok(())
    }

    fn start(&mut self, role: Role) -> Result<()> {
        let Some(sending) = admit(self, &self.root, role)? else {
            return Ok(());
        };
        let mut services = Services::load(&self.root)?;
        let service = services.role(role);
        service.loaded = true;
        service.running = true;
        service.driver_active = true;
        service.sending = sending;
        self.root.store(SERVICES, &services)?;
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
    fn load(root: &Root) -> Result<(Self, String)> {
        let bytes = root.read(CHECKPOINT)?.ok_or(Error::Checkpoint)?;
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
        if self.claims.is_started()
            || self.failures.iter().any(|(s, n)| *n == 0 || !managed(s))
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
        state.paused_by_gate = true;
        state
            .claims
            .scheduled(&config.schedule, self.last_tick_ms)
            .map_err(|_| Error::Checkpoint)?;
        if self.last_tick_ms > 0 {
            state.heartbeat(config, self.last_tick_ms)?;
        }
        Ok(state)
    }

    fn advanced(&self, state: &Progress, paused: bool, files: Option<Value>) -> Self {
        Self {
            claims: state.claims.legacy(paused),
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

/// A pinned batch and the files it lists, by room in the order of a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    sha: String,
    at: u64,
    files: Vec<(String, Vec<files::Listed>)>,
}

/// What one copy knows. Pause and heartbeat changes are left out, because
/// they carry no evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    tick: u64,
    cycles: u64,
    /// The batch that was pinned and is not finished.
    batch: Option<Batch>,
    /// Known messages and the newest message time per room.
    dedupe: RelayState,
    /// Every Save, with its proof and whether it was confirmed.
    saves: BTreeMap<String, (String, bool)>,
    /// Message state. Only a collection changes it.
    messages: String,
    /// The file claims. An unfinished batch may still move them on.
    files: Option<Value>,
    /// Schedule claims and failures.
    control: String,
    /// The old checkpoint has no room revision, so it cannot be compared.
    revision: Option<u64>,
    rooms: String,
}

impl Evidence {
    fn new(state: &Progress, files: Option<&Value>, config: &Runtime) -> Result<Self> {
        bounded(&state.dedupe)?;
        let claims = state.claims.legacy(false);
        let batch = state.pending.as_ref().map(|intent| {
            let mut files = Vec::new();
            for room in config.managed_rooms() {
                if let Some(captures) = intent.files.get(&room.slug) {
                    let listed = captures.iter().map(|c| c.listed(&room.slug, &room.name));
                    files.push((room.slug.clone(), listed.collect::<Result<_>>()?));
                }
            }
            Ok::<_, Error>(Batch {
                sha: digest(intent)?,
                at: intent.at_ms,
                files,
            })
        });
        Ok(Self {
            tick: state.last_tick_ms,
            cycles: state.health.cycles,
            batch: batch.transpose()?,
            dedupe: state.dedupe.clone(),
            saves: files.map(files::saves).transpose()?.unwrap_or_default(),
            messages: digest(&(
                &state.dedupe,
                &state.dates,
                state.health.messages,
                state.health.content_differences,
            ))?,
            files: files.cloned(),
            control: digest(&(claims, &state.failures, &state.failure_cycles))?,
            revision: Some(state.revision.unwrap_or_default()),
            rooms: digest(&state.overrides)?,
        })
    }

    fn of(saved: &Checkpoint, config: &Runtime) -> Result<Self> {
        let claims = saved.file_claims.as_ref().map(files::normal).transpose()?;
        Ok(Self {
            revision: None,
            ..Self::new(&saved.progress(config, 0)?, claims.as_ref(), config)?
        })
    }

    fn newer_rooms(&self, found: &Self) -> bool {
        found.revision > Some(self.revision.unwrap_or_default())
    }

    fn behind(&self, found: &Self) -> bool {
        let at = |s: &String| crate::bus::timestamp(s).ok();
        found.tick < self.tick
            || found.cycles < self.cycles
            || found.revision.is_some() && found.revision < self.revision
            || self
                .dedupe
                .high_water
                .iter()
                .any(|(room, water)| found.dedupe.high_water.get(room).and_then(at) < at(water))
            || self.lost(found)
    }

    // Counters alone do not prove that a newer copy kept what was known. A
    // message leaves only by the rule of its own list, and only its outcome
    // closes a claim.
    fn lost(&self, found: &Self) -> bool {
        let mut rooms = self.dedupe.rings.keys().chain(self.dedupe.retry.keys());
        rooms.any(|room| !self.kept(found, room))
            || self.saves.iter().any(|(key, (proof, done))| {
                !found
                    .saves
                    .get(key)
                    .is_some_and(|(p, d)| p == proof && (*d || !done))
            })
    }

    /// Both relays add to a list only at its front, never reorder it and cut
    /// it at its end. What is left of a recorded list therefore ends the
    /// found one, and only a full list may have dropped the rest.
    fn kept(&self, found: &Self, room: &str) -> bool {
        fn of<'a>(lists: &'a BTreeMap<String, Vec<String>>, room: &str) -> &'a [String] {
            lists.get(room).map_or(&[], Vec::as_slice)
        }
        let (old, new) = (of(&self.dedupe.rings, room), of(&found.dedupe.rings, room));
        if new.len() == HISTORY {
            // Nothing recorded is left at the end, so any number of messages
            // may have passed. A missing retry proves nothing then.
            if !(1..=old.len()).any(|n| new.ends_with(&old[..n])) {
                return true;
            }
        } else if !new.ends_with(old) {
            return false;
        }
        // Success takes an entry out of any place. A message the record
        // already remembered can have succeeded and been cut since.
        let (before, now) = (of(&self.dedupe.retry, room), of(&found.dedupe.retry, room));
        let open = |list: &[String]| -> Vec<String> {
            let known = |hash| new.contains(hash) || old.contains(hash);
            list.iter().filter(|h| !known(h)).cloned().collect()
        };
        let (left, open) = (open(before), open(now));
        // The most entries this list can have held since the record. Later
        // successes may have shortened a list that was full. A pinned batch
        // also cuts it, and finishing puts the list from before it back. A
        // message in both found lists took one place.
        let passed =
            |hash: &&String| !now.contains(hash) && (!old.contains(hash) || before.contains(hash));
        let most = now.len() + new.iter().filter(passed).count();
        most >= HISTORY || open.ends_with(&left)
    }

    // Changed evidence needs a counter that moved with it. Equal counters
    // with different content cannot be ordered. A pinned batch is newer than
    // the same cycle without one. While it stays pinned, only its own Saves
    // may move on.
    fn reached(&self, found: &Self) -> bool {
        let cycle = found.cycles > self.cycles || found.batch.is_some() && self.batch.is_none();
        let work = found.batch == self.batch
            && found.messages == self.messages
            && (found.files == self.files || self.moved_by_batch(found));
        !self.behind(found)
            && (cycle || work)
            && (cycle || found.tick > self.tick || found.control == self.control)
            && (self.newer_rooms(found) || found.rooms == self.rooms)
    }

    /// The file claims differ only by what the pinned batch itself writes.
    fn moved_by_batch(&self, found: &Self) -> bool {
        self.batch.as_ref().is_some_and(|batch| {
            let (before, after) = (self.files.as_ref(), found.files.as_ref());
            files::only_moved_by(&batch.files, batch.at, before, after)
        })
    }

    // The same evidence, whatever a pause or a heartbeat rewrote.
    fn same(&self, found: &Self) -> bool {
        found.cycles == self.cycles
            && found.batch == self.batch
            && found.messages == self.messages
            && found.files == self.files
            && found.control == self.control
            && found.rooms == self.rooms
    }
}

/// No relay writes a longer list or the same message twice into one.
fn bounded(dedupe: &RelayState) -> Result<()> {
    for list in dedupe.rings.values().chain(dedupe.retry.values()) {
        if list.len() > HISTORY || list.iter().collect::<BTreeSet<_>>().len() < list.len() {
            return Err(Error::Checkpoint);
        }
    }
    Ok(())
}

/// Both copies when they last agreed. Only achan rewrites its own file for a
/// pause, so the old checkpoint is compared by bytes.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Synced {
    old: String,
    relay: Evidence,
}

/// A transfer in progress, saved before its first write. A retry can then
/// tell its own partial write from someone else's change.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    old: [String; 2],
    relay: Evidence,
    /// Progress and ledger bytes before and after an import.
    files: Option<[[Option<String>; 2]; 2]>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    /// The marker's content, which is the request's fingerprint.
    marker: String,
    resolved: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: String,
    phase: Phase,
    /// Why the last transition stopped in Held.
    reason: Option<String>,
    /// The newest known evidence. It only rises and is never cleared.
    record: Option<Evidence>,
    synced: Option<Synced>,
    planned: Option<Plan>,
    /// Verified send attempts seen so far. An open one never leaves this list.
    attempts: BTreeMap<String, Attempt>,
    /// Old v1 sends seen so far and whether they are done. None may leave this
    /// list or open again, whoever owns the bus.
    sends: BTreeMap<String, bool>,
    /// Whether the operator last chose a pause. The gate's own never counts.
    paused: bool,
    /// Achan ran since the last transfer, so the status it published is its
    /// own.
    resumed: bool,
    /// The two services of the open round. Another pair cannot go on with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    services: Option<String>,
    /// The room achan had to begin with when the old relay took over. The old
    /// checkpoint has no place for it, so the next takeover gives it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume: Option<String>,
}

const REASONS: [&str; 23] = [
    "checkpoint",
    "checkpoint_changed",
    "dual_ownership",
    "file_evidence",
    "forward_state",
    "held",
    "incompatible_protocol",
    "older_checkpoint",
    "relay_binding",
    "relay_config",
    "relay_marker",
    "relay_state_present",
    "respawn",
    "room_changes",
    "room_mapping",
    "send_evidence",
    "send_setting",
    "sending_on",
    "service_definitions",
    "start_failed",
    "unfinished_publication",
    "unfinished_rollback",
    "untrusted_program",
];

/// Evidence that does not fit is held. Contention and storage errors are not
/// evidence, and the same command can be repeated.
enum Stop {
    Hold(&'static str),
    Fail(Error),
}

impl From<Stop> for Error {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Hold("sending_on") => Self::Forbidden,
            Stop::Hold(_) => Self::Checkpoint,
            Stop::Fail(error) => error,
        }
    }
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Fail(error)
    }
}

type Reason = &'static str;
type Checked<T> = std::result::Result<T, Stop>;

fn because(reason: &'static str) -> impl Fn(Error) -> Stop {
    move |error| match error {
        Error::Busy | Error::Storage | Error::Service => Stop::Fail(error),
        _ => Stop::Hold(reason),
    }
}

/// Contention, a storage error or a failed service call. The command can be
/// repeated as it is.
fn repeatable(error: &Error) -> bool {
    matches!(
        error,
        Error::Busy | Error::Storage | Error::Driver | Error::Service
    )
}

struct Old {
    saved: Checkpoint,
    sha: String,
    evidence: Evidence,
    same: bool,
}

struct Current {
    config: Runtime,
    state: Progress,
    claims: Option<Value>,
    evidence: Evidence,
    same: bool,
}

fn settle(old: String, relay: Evidence) -> (Need, Evidence) {
    let evidence = relay.clone();
    (Need::Settle(Box::new(Synced { old, relay })), evidence)
}

enum Relay {
    Absent,
    /// Only this rehearsal's own interrupted import. Achan never ran on it.
    Unfinished,
    Found(Box<Current>),
}

enum Need {
    /// There is no usable relay state yet. An interrupted import stays planned.
    Nothing,
    /// The next owner's copy is already current. Record what both are now.
    Settle(Box<Synced>),
    Import(Box<Old>),
    Export(Box<Old>, Box<Current>),
}

// Achan publishes a finished cycle before it saves its state. A newer one on
// the bus means that state was lost. The bus can only veto.
fn published_after(state: &Progress, seen: &Reading) -> Result<bool> {
    let at = |s: &str| crate::bus::timestamp(s).ok();
    let shown = seen
        .file(PUBLISHED)?
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|status| status["last_cycle_finished"].as_str().and_then(at));
    let saved = state.health.last_cycle_finished.as_deref().and_then(at);
    Ok(shown.is_some() && shown > saved)
}

struct Gate {
    root: Root,
    journal: Journal,
    /// The names of both services that were compared with the journal.
    pair: String,
    /// The relay's own locks. While they are held no session can start.
    locks: Option<[Lock; 2]>,
    /// Held with them, so that no `pause` or `resume` leaves a request for the
    /// next owner. It is released after them.
    turn: Option<Lock>,
    _lock: Option<Lock>,
}

impl Gate {
    fn open(path: &Path, manager: &impl ServiceManager, change: bool) -> Result<Self> {
        let root = Root::open_as(path, Some(manager.dir()))?;
        let lock = change.then(|| root.lock()).transpose()?;
        let saved: Option<Journal> = root.load(JOURNAL)?;
        // Every saved journal has a record. Without it nothing can be judged.
        if saved.as_ref().is_some_and(|j| j.record.is_none()) {
            return Err(Error::Checkpoint);
        }
        let journal = saved.unwrap_or(Journal {
            schema: "achan-takeover/v3".into(),
            phase: Phase::Legacy,
            reason: None,
            record: None,
            synced: None,
            planned: None,
            attempts: BTreeMap::new(),
            sends: BTreeMap::new(),
            paused: true,
            resumed: false,
            services: None,
            resume: None,
        });
        if journal.schema != "achan-takeover/v3" {
            return Err(Error::Checkpoint);
        }
        // A rollback starts the old relay again, so the services stay the same
        // in every later round too.
        let pair = manager.identity();
        if pair.trim().is_empty()
            || journal.record.is_some() && journal.services.as_ref() != Some(&pair)
        {
            return Err(Error::ServiceBinding);
        }
        Ok(Self {
            root,
            journal,
            pair,
            locks: None,
            turn: None,
            _lock: lock,
        })
    }

    fn save(&self) -> Result<()> {
        self.root.store(JOURNAL, &self.journal)
    }

    fn enter(&mut self, phase: Phase) -> Result<()> {
        self.journal.phase = phase;
        self.save()
    }

    fn reached(&self, found: &Evidence) -> bool {
        self.journal
            .record
            .as_ref()
            .is_none_or(|record| record.reached(found))
    }

    // The marker is what stops a second attempt. It may only leave after a
    // matching result was seen, and that result may not go back. A v1 send may
    // not leave or open again.
    fn lost(&self, seen: &Reading) -> bool {
        let mut attempts = self.journal.attempts.iter();
        let mut sends = self.journal.sends.iter();
        let now: BTreeMap<_, _> = seen.sends().collect();
        attempts.any(|(id, known)| match seen.attempts.get(id) {
            Some(now) => now.marker != known.marker || known.resolved && !now.resolved,
            None => !known.resolved,
        }) || seen.checkpoint.is_some()
            // An unreadable checkpoint blocks by itself. It lost no send.
            && sends.any(|(id, done)| !now.get(id).is_some_and(|now| *now || !done))
    }

    /// Whether no send evidence is damaged or lost.
    fn sound(&self, seen: &Reading) -> bool {
        !seen.damaged && !self.lost(seen)
    }

    /// The only reader. This alone changes nothing.
    fn reading(&self) -> Result<Reading> {
        self.root
            .reading(self.journal.sends.keys().cloned().collect())
    }

    /// The reading of a command. What it proves is saved before anything can
    /// refuse the copies. Before the first record there is no journal yet.
    fn take(&mut self) -> Result<Reading> {
        let seen = self.reading()?;
        if self.keep(&seen) && self.journal.record.is_some() {
            self.save()?;
        }
        Ok(seen)
    }

    /// Attempts and the completion files of recorded sends are proof whatever
    /// the checkpoint says. Returns whether anything was new.
    fn keep(&mut self, seen: &Reading) -> bool {
        let mut new = false;
        for (id, now) in &seen.attempts {
            let Some(known) = self.journal.attempts.get_mut(id) else {
                self.journal.attempts.insert(id.clone(), now.clone());
                new = true;
                continue;
            };
            if now.resolved && !known.resolved && now.marker == known.marker {
                known.resolved = true;
                new = true;
            }
        }
        for id in &seen.completed {
            if let Some(done @ false) = self.journal.sends.get_mut(id) {
                *done = true;
                new = true;
            }
        }
        new
    }

    /// What the checkpoint says about its sends, once this reading of it was
    /// accepted. From a refused one it could make the right one look lost.
    fn claim(&mut self, seen: &Reading) {
        for (id, done) in seen.sends() {
            *self.journal.sends.entry(id.clone()).or_default() |= done;
        }
    }

    /// Only for evidence the gate accepted.
    fn raise(&mut self, found: &Evidence) {
        let revision = self.journal.record.take().and_then(|r| r.revision);
        self.journal.record = Some(Evidence {
            revision: found.revision.max(revision),
            ..found.clone()
        });
    }

    // The published manifest must match the claims of the copy to be used.
    fn files(&self, claims: Option<&Value>, seen: &Reading) -> Checked<()> {
        seen.manifest()
            .and_then(|manifest| files::inspect(claims, &manifest))
            .map(|_| ())
            .map_err(because("file_evidence"))
    }

    fn old(&self, config: &Runtime, seen: &Reading) -> Checked<Old> {
        let found = seen.checkpoint.clone();
        let (saved, sha) = found.ok_or(Stop::Hold("checkpoint"))?;
        if saved.protocol != "kakao-relay/v1" {
            return Err(Stop::Hold("incompatible_protocol"));
        }
        if !saved.maps(config) {
            return Err(Stop::Hold("room_mapping"));
        }
        let evidence = Evidence::of(&saved, config).map_err(because("checkpoint"))?;
        let same = self.agreed_on(&sha);
        Ok(Old {
            saved,
            sha,
            evidence,
            same,
        })
    }

    /// Whether these are the old checkpoint's bytes of the last agreement, or
    /// of the transfer that was planned since.
    fn agreed_on(&self, old: &String) -> bool {
        let journal = &self.journal;
        journal.synced.as_ref().is_some_and(|s| s.old == *old)
            || journal
                .planned
                .as_ref()
                .is_some_and(|p| p.old.contains(old))
    }

    fn relay(&self, seen: &Reading) -> Checked<Relay> {
        let journal = &self.journal;
        let found = seen.hashes()?;
        if journal.synced.is_none() && journal.planned.is_none() {
            return match found {
                [None, None] => Ok(Relay::Absent),
                _ => Err(Stop::Hold("relay_state_present")),
            };
        }
        if let Some([before, after]) = journal.planned.as_ref().and_then(|p| p.files.as_ref())
            && found != *after
            && (0..2).all(|i| found[i] == before[i] || found[i] == after[i])
        {
            return Ok(Relay::Unfinished);
        }
        if found[0].is_none() {
            return Err(Stop::Hold("forward_state"));
        }
        let mut config = seen.config()?;
        let state = seen.state(&mut config)?;
        let claims = if state.file_ledger {
            let bytes = seen.file(LEDGER)?;
            let claims = files::export(&bytes.ok_or(Stop::Hold("file_evidence"))?);
            Some(claims.map_err(because("file_evidence"))?)
        } else {
            None
        };
        if journal.resumed && state.pending.is_none() && published_after(&state, seen)? {
            return Err(Stop::Hold("forward_state"));
        }
        let evidence =
            Evidence::new(&state, claims.as_ref(), &config).map_err(because("forward_state"))?;
        let same = journal
            .synced
            .as_ref()
            .is_some_and(|s| s.relay.same(&evidence))
            || journal
                .planned
                .as_ref()
                .is_some_and(|p| p.relay.same(&evidence));
        Ok(Relay::Found(Box::new(Current {
            config,
            state,
            claims,
            evidence,
            same,
        })))
    }

    // Achan may run or continue on its own state.
    fn relay_ready(&self, seen: &Reading) -> Checked<Box<Current>> {
        let Relay::Found(relay) = self.relay(seen)? else {
            return Err(Stop::Hold("forward_state"));
        };
        if !self.reached(&relay.evidence) {
            return Err(Stop::Hold("forward_state"));
        }
        self.published(&relay, seen)?;
        Ok(relay)
    }

    // An unfinished publication is achan's own to complete.
    fn published(&self, relay: &Current, seen: &Reading) -> Checked<()> {
        if relay.state.pending.is_none() {
            return self.files(relay.claims.as_ref(), seen);
        }
        seen.manifest()
            .and_then(|manifest| files::inspect_pinned(relay.claims.as_ref(), &manifest))
            .map_err(because("file_evidence"))
    }

    /// Record what is accepted now, so that it cannot go back while the
    /// services stop. After an error that can be repeated nothing is stopped.
    /// A takeover stops nothing after any error. For a rollback, any other
    /// error comes back for when both have stopped. Damaged or lost send
    /// evidence becomes the journal's reason, which the next phase saves. It
    /// ends in a hold after the stop, even if it looks right by then.
    fn accept(&mut self, to: Role) -> Result<Result<()>> {
        let seen = self.take()?;
        let sound = self.sound(&seen);
        let compared = match self.compare(to, &seen) {
            Ok((need, evidence)) => {
                // Damaged or lost sends refuse the checkpoint. Its evidence
                // and its sends could keep the right one out for good. The
                // new relay's own evidence does not depend on them.
                let relay = match need {
                    Need::Export(..) => true,
                    Need::Settle(_) => to == Role::Achan,
                    Need::Nothing | Need::Import(_) => false,
                };
                if sound || relay {
                    self.raise(&evidence);
                }
                if sound {
                    self.claim(&seen);
                }
                Ok(())
            }
            // Compared again after the stop.
            Err(Stop::Hold(_)) => Ok(()),
            Err(Stop::Fail(error)) if to == Role::Achan || repeatable(&error) => {
                return Err(error);
            }
            Err(Stop::Fail(error)) => Err(error),
        };
        // Only a new decision from Held clears an earlier one.
        if self.journal.phase == Phase::Held {
            self.journal.reason = None;
        }
        if !sound {
            self.journal.reason = Some("send_evidence".into());
        }
        Ok(compared)
    }

    /// The check after the stop, unless a hold was already decided. An error
    /// from before the stop comes first. What is accepted here is saved. The
    /// transfer uses the same reading.
    fn settled(
        &mut self,
        manager: &impl ServiceManager,
        to: Role,
        accepted: Result<()>,
    ) -> Checked<(Need, Reading)> {
        accepted?;
        let seen = self.take()?;
        self.clear(manager, to, &seen)?;
        let (need, evidence) = self.compare(to, &seen)?;
        self.raise(&evidence);
        self.claim(&seen);
        // The old relay worked since the last agreement, so its own pause
        // setting is the newest choice.
        if let Some((saved, sha)) = &seen.checkpoint
            && !self.agreed_on(sha)
        {
            self.journal.paused = saved.claims.paused;
        }
        self.save()?;
        Ok((need, seen))
    }

    /// The only decision about which evidence the next owner gets. The record
    /// comes first. Who changed what since the last transfer comes second.
    fn compare(&self, to: Role, seen: &Reading) -> Checked<(Need, Evidence)> {
        let old = self.old(&seen.config()?, seen)?;
        let old_reached = self.reached(&old.evidence);
        let relay = match self.relay(seen)? {
            Relay::Found(relay) => relay,
            Relay::Absent | Relay::Unfinished if !old_reached => {
                return Err(Stop::Hold("older_checkpoint"));
            }
            Relay::Absent | Relay::Unfinished => return self.use_old(to, old, None, seen),
        };
        let relay_reached = self.reached(&relay.evidence);
        // If both look like the last transfer, the last owner lost its state.
        let both = !old_reached && !relay_reached && old.same && relay.same;
        if !relay_reached && !relay.same || both && self.journal.resumed {
            return Err(Stop::Hold("forward_state"));
        }
        if !old_reached && !old.same || both {
            return Err(Stop::Hold("older_checkpoint"));
        }
        if !old.same && !relay.same {
            return Err(Stop::Hold("checkpoint_changed"));
        }
        // A pause is not evidence, but the operator's last choice still counts.
        let pause = to == Role::Legacy
            && old.same
            && relay_reached
            && self.journal.paused != old.saved.claims.paused;
        if relay.same && old_reached && !pause {
            if to == Role::Achan && old.same && relay_reached {
                self.relay_ready(seen)?;
                return Ok(settle(old.sha, relay.evidence));
            }
            return self.use_old(to, old, Some(relay.evidence), seen);
        }
        if to == Role::Achan {
            // The relay moved on from this same checkpoint. Achan continues.
            self.relay_ready(seen)?;
            return Ok(settle(old.sha, relay.evidence));
        }
        if relay.state.pending.is_some() {
            return Err(Stop::Hold("unfinished_publication"));
        }
        if !relay.state.overrides.is_empty() {
            return Err(Stop::Hold("room_changes"));
        }
        self.files(relay.claims.as_ref(), seen)?;
        let evidence = relay.evidence.clone();
        Ok((Need::Export(Box::new(old), relay), evidence))
    }

    fn use_old(
        &self,
        to: Role,
        old: Old,
        relay: Option<Evidence>,
        seen: &Reading,
    ) -> Checked<(Need, Evidence)> {
        self.files(old.saved.file_claims.as_ref(), seen)?;
        let evidence = old.evidence.clone();
        if to == Role::Legacy {
            let need = relay.map_or(Need::Nothing, |relay| settle(old.sha, relay).0);
            return Ok((need, evidence));
        }
        // A ledger the checkpoint does not know would be left behind.
        if old.saved.file_claims.is_none() && seen.hashes()?[1].is_some() {
            return Err(Stop::Hold("file_evidence"));
        }
        Ok((Need::Import(Box::new(old)), evidence))
    }

    /// Stop both services, force sending off and own the relay. Everything is
    /// attempted before the first error is returned.
    fn stop_all(&mut self, manager: &mut impl ServiceManager) -> Result<()> {
        let stopped = self.stop_services(manager);
        let owned = self.own();
        stopped.and(owned)
    }

    fn stop_services(&self, manager: &mut impl ServiceManager) -> Result<()> {
        let achan = halt(manager, Role::Achan);
        let legacy = halt(manager, Role::Legacy);
        let off = self.root.force_off();
        achan.and(legacy).and(off)
    }

    // A stopped service does not prove that its last writer finished. Pause
    // achan under the same locks that every session needs, and keep them.
    fn own(&mut self) -> Result<()> {
        if self.turn.is_none() {
            self.turn = Some(Lock::acquire(self.root.relay.root.try_clone()?)?);
        }
        if self.locks.is_none() {
            self.locks = Some(self.root.relay_locks()?);
        }
        let seen = self.take()?;
        let mut relay = match self.relay_ready(&seen) {
            Ok(relay) => relay,
            // A failed read must not hide the operator's pause.
            Err(Stop::Fail(error)) => return Err(error),
            // Damaged or older state is held later. It is not rewritten here.
            Err(Stop::Hold(_)) => return Ok(()),
        };
        let paused = relay.state.claims.paused;
        let held = paused && relay.state.paused_by_gate;
        // Under the locks no operator can change this any more. It is saved
        // before the gate's pause takes its place, and counts only once. A
        // pause that still waits counts too. A resume that waits is only
        // dropped, since no run applied it and a pause is the safe side. Only a
        // live relay takes requests.
        let live = relay.config.is_live();
        let asked = live
            && self
                .locks
                .as_ref()
                .is_some_and(|locks| pausing(&locks[0].0));
        let chosen = asked || if held { self.journal.paused } else { paused };
        if !held || chosen != self.journal.paused {
            self.journal.paused = chosen;
            self.save()?;
        }
        let Some(locks) = self.locks.take() else {
            return Err(Error::Busy);
        };
        let (path, dir) = (self.root.relay_path(), &self.root.relay.root);
        let (done, locks) = match Session::adopt(&path, dir, locks, false, live) {
            Ok(session) => {
                let (state, config) = (&mut relay.state, &relay.config);
                let done = if held {
                    // The other relay may have reported itself since then.
                    state.finish(&session, &mut || Ok(()))
                } else {
                    state.set_pause(config, &session, true, true)
                };
                let done = done.and_then(|()| match live {
                    true => forget(&session.locks[0].0),
                    false => Ok(()),
                });
                (done, session.release())
            }
            Err((error @ (Error::Busy | Error::Storage), locks)) => (Err(error), locks),
            Err((_, locks)) => (Ok(()), locks),
        };
        self.locks = Some(locks);
        done
    }

    fn transfer(
        &mut self,
        (need, seen): (Need, Reading),
        step: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        match need {
            Need::Nothing => Ok(()),
            Need::Settle(now) => self.agreed(now.old, now.relay),
            Need::Import(old) => self.import(&old, &seen, step),
            Need::Export(old, relay) => self.export(&old, &relay, step),
        }
    }

    fn import(
        &mut self,
        old: &Old,
        seen: &Reading,
        step: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let config = seen.config()?;
        let saved = &old.saved;
        let pending = files::inspect(saved.file_claims.as_ref(), &seen.manifest()?)?;
        let mut state = saved.progress(&config, pending)?;
        // The revision belongs to achan alone and must not fall.
        state.revision = self
            .journal
            .record
            .as_ref()
            .and_then(|r| r.revision)
            .filter(|r| *r > 0);
        state.resume.clone_from(&self.journal.resume);
        let claims = saved.file_claims.as_ref().map(files::normal).transpose()?;
        let evidence = Evidence::new(&state, claims.as_ref(), &config)?;
        let before = seen.hashes()?;
        let ledger = saved.file_claims.as_ref().map(files::sealed).transpose()?;
        let progress = state.sealed()?;
        let after = [
            Some(sha(&progress)),
            ledger.map_or(before[1].clone(), |bytes| Some(sha(&bytes))),
        ];
        self.journal.resumed = false;
        self.journal.planned = Some(Plan {
            old: [old.sha.clone(), old.sha.clone()],
            relay: evidence.clone(),
            files: Some([before, after]),
        });
        self.save()?;
        step("import_planned")?;
        let locks = self.locks.take().ok_or(Error::Busy)?;
        let session = match Session::adopt(
            &self.root.relay_path(),
            &self.root.relay.root,
            locks,
            true,
            config.is_live(),
        ) {
            Ok(session) => session,
            Err((error, locks)) => {
                self.locks = Some(locks);
                return Err(error);
            }
        };
        let mut write = || {
            let mut guard = || Ok(());
            // What was asked of an earlier state says nothing about this one.
            if config.is_live() {
                forget(&session.locks[0].0)?;
            }
            if let Some(claims) = &saved.file_claims {
                files::import(&session, claims, &mut guard)?;
            }
            step("ledger_imported")?;
            let dedupe = session.local().join("dedupe.json");
            session.put(&dedupe, &encode(&state.dedupe)?, false, &mut guard)?;
            // The state is last. Without it the relay refuses to start.
            // The bus reports the pause even before the first tick.
            state.finish(&session, &mut guard)
        };
        let written = write();
        self.locks = Some(session.release());
        written?;
        step("import_written")?;
        self.agreed(old.sha.clone(), evidence)?;
        step("imported")
    }

    fn export(
        &mut self,
        old: &Old,
        relay: &Current,
        step: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let next = old
            .saved
            .advanced(&relay.state, self.journal.paused, relay.claims.clone());
        let bytes = encode(&next)?;
        self.journal.resume.clone_from(&relay.state.resume);
        self.journal.planned = Some(Plan {
            old: [old.sha.clone(), sha(&bytes)],
            relay: relay.evidence.clone(),
            files: None,
        });
        self.save()?;
        step("export_planned")?;
        self.root.write(CHECKPOINT, &bytes)?;
        step("export_written")?;
        self.agreed(sha(&bytes), relay.evidence.clone())?;
        step("exported")
    }

    fn agreed(&mut self, old: String, relay: Evidence) -> Result<()> {
        self.journal.synced = Some(Synced { old, relay });
        self.journal.planned = None;
        self.journal.resumed = false;
        self.save()
    }

    /// The only start. After it was tried, every error ends in a hold.
    fn start(&mut self, manager: &mut impl ServiceManager, role: Role) -> Result<()> {
        let seen = self.take()?;
        match self.ready(manager, role, &seen) {
            // Recorded first. The start itself takes time.
            Ok(evidence) => self.record(role, &evidence, &seen)?,
            Err(Stop::Fail(error)) => return Err(error),
            Err(hold) => return self.guarded(manager, Err(hold)),
        }
        if role == Role::Achan {
            // Achan takes the same locks itself. The check after its start
            // reads the evidence again without them. An operator still waits,
            // since a start that fails can change the owner again.
            self.locks = None;
        }
        let started = manager.start(role).map_err(Stop::from).and_then(|()| {
            let seen = self.take()?;
            self.confirm(manager, role, &seen)
        });
        if role == Role::Achan && started.is_ok() {
            self.turn = None;
        }
        self.guarded(manager, started)
    }

    /// Nothing blocks the running owner. What it was accepted with, such as a
    /// completion that just arrived, is recorded before any success.
    fn confirm(
        &mut self,
        manager: &impl ServiceManager,
        role: Role,
        seen: &Reading,
    ) -> Checked<()> {
        let evidence = self.verify(manager, role, seen)?;
        Ok(self.record(role, &evidence, seen)?)
    }

    fn record(&mut self, role: Role, evidence: &Evidence, seen: &Reading) -> Result<()> {
        self.raise(evidence);
        // This check compares the old checkpoint only for the old relay.
        if role == Role::Legacy {
            self.claim(seen);
        }
        self.save()
    }

    /// Everything that would have blocked this running owner's start.
    fn verify(
        &self,
        manager: &impl ServiceManager,
        role: Role,
        seen: &Reading,
    ) -> Checked<Evidence> {
        if !manager.status(role)?.running {
            return Err(Error::Incumbent.into());
        }
        self.ready(manager, role, seen)
    }

    /// Nothing blocks this owner, and its own copy is not behind the record.
    fn ready(
        &self,
        manager: &impl ServiceManager,
        role: Role,
        seen: &Reading,
    ) -> Checked<Evidence> {
        self.clear(manager, role, seen)?;
        match role {
            Role::Achan => self.relay_ready(seen).map(|relay| relay.evidence),
            Role::Legacy => {
                let old = self.old(&seen.config()?, seen)?;
                if !self.reached(&old.evidence) {
                    return Err(Stop::Hold("older_checkpoint"));
                }
                self.files(old.saved.file_claims.as_ref(), seen)?;
                Ok(old.evidence)
            }
        }
    }

    fn guarded<T>(&mut self, manager: &mut impl ServiceManager, result: Checked<T>) -> Result<T> {
        let stop = match result {
            Ok(value) => return Ok(value),
            Err(stop) => stop,
        };
        let reason = match stop {
            Stop::Hold(reason) => reason,
            Stop::Fail(_) => "start_failed",
        };
        // Saved first, so that an interruption cannot lose the decision. A
        // failed cleanup never hides the first error.
        self.journal.reason = Some(reason.into());
        let _ = self.enter(Phase::Held);
        let _ = self.stop_services(manager);
        Err(stop.into())
    }

    /// The owner runs. It is reported only if nothing blocks it by now.
    fn finish(&mut self, manager: &mut impl ServiceManager, role: Role) -> Result<Preview> {
        let phase = match role {
            Role::Achan => Phase::Active,
            Role::Legacy => Phase::RolledBack,
        };
        let done = self
            .enter(phase)
            .and_then(|()| self.take())
            .and_then(|seen| Ok((self.look(manager, &seen)?, seen)))
            .map_err(Stop::from)
            // The report and the last check use the same reading.
            .and_then(|(found, seen)| {
                // The report compared the old checkpoint, whoever owns now.
                if found.compatible {
                    self.claim(&seen);
                }
                self.confirm(manager, role, &seen).map(|()| found)
            });
        self.guarded(manager, done)
    }

    fn stay_held(&mut self, manager: &impl ServiceManager, reason: &str) -> Result<Preview> {
        self.journal.reason = Some(reason.into());
        self.enter(Phase::Held)?;
        let seen = self.take()?;
        self.look(manager, &seen)
    }

    /// The one list of what blocks a start or a collection, apart from how
    /// the copies compare. With an owner, nothing may be able to send.
    fn conditions(
        &self,
        manager: &impl ServiceManager,
        owner: Option<Role>,
        seen: &Reading,
    ) -> Checked<Vec<Reason>> {
        // Contention and storage errors are not conditions.
        let add = |found: &mut Vec<Reason>, reason, result: Result<()>| {
            match result.map_err(because(reason)) {
                Err(Stop::Hold(reason)) if !found.contains(&reason) => found.push(reason),
                Err(Stop::Fail(error)) => return Err(error),
                _ => {}
            }
            Ok(())
        };
        let mut found = Vec::new();
        let mut sending = false;
        match (manager.status(Role::Legacy), manager.status(Role::Achan)) {
            (Ok(legacy), Ok(achan)) => {
                sending = achan.sending || owner.is_some() && legacy.sending;
                if !legacy.quiet() && !achan.quiet() {
                    found.push("dual_ownership");
                }
                if legacy.always_respawns || achan.always_respawns {
                    found.push("respawn");
                }
                if !legacy.trusted || !achan.trusted {
                    found.push("untrusted_program");
                }
            }
            (legacy, achan) => {
                for status in [legacy, achan] {
                    add(&mut found, "service_definitions", status.map(|_| ()))?;
                }
            }
        }
        match self.root.sending() {
            Ok(on) => sending |= on && owner.is_some(),
            Err(error) => add(&mut found, "send_setting", Err(error))?,
        }
        if sending {
            found.insert(0, "sending_on");
        }
        if seen.live.is_none() {
            found.push("relay_marker");
        }
        let bound = Session::inspect_import(&self.root.relay_path(), &self.root.relay);
        add(&mut found, "relay_binding", bound)?;
        if seen.file("relay/local/snapshot.sha256")?.is_some() {
            found.push("relay_state_present");
        }
        match seen.config() {
            Err(Stop::Hold(reason)) => found.push(reason),
            Err(fail) => return Err(fail),
            Ok(_) => {}
        }
        if seen.checkpoint.is_none() {
            found.push("checkpoint");
        }
        // A lost or damaged result hides whether a request was sent.
        if !self.sound(seen) {
            found.push("send_evidence");
        }
        Ok(found)
    }

    /// The first condition decides. Every owner passes this before its start,
    /// after it, and before a collection.
    fn clear(&self, manager: &impl ServiceManager, owner: Role, seen: &Reading) -> Checked<()> {
        self.root.unmoved()?;
        match self.conditions(manager, Some(owner), seen)?.first() {
            Some(reason) => Err(Stop::Hold(reason)),
            None => Ok(()),
        }
    }

    fn preview(&self, manager: &impl ServiceManager) -> Result<Preview> {
        self.look(manager, &self.reading()?)
    }

    fn look(&self, manager: &impl ServiceManager, seen: &Reading) -> Result<Preview> {
        let next = match self.journal.phase {
            Phase::Legacy | Phase::RolledBack | Phase::TakingOver => Role::Achan,
            _ => Role::Legacy,
        };
        self.report(manager, seen, self.compare(next, seen).map(drop))
    }

    /// The conditions, how the copies compared for the next step, and counts.
    fn report(
        &self,
        manager: &impl ServiceManager,
        seen: &Reading,
        compared: Checked<()>,
    ) -> Result<Preview> {
        let (root, journal) = (&self.root, &self.journal);
        let mut blockers = Vec::new();
        let mut block = |name| {
            if !blockers.contains(&name) {
                blockers.push(name);
            }
        };
        let owner = (journal.phase == Phase::Active).then_some(Role::Achan);
        for reason in self.conditions(manager, owner, seen)? {
            block(reason);
        }
        // The phase alone would hide why a transition stopped.
        let reason = match journal.phase {
            Phase::Held => Some(journal.reason.as_deref().unwrap_or("held")),
            Phase::RollingBack => Some("unfinished_rollback"),
            _ => None,
        };
        // A transition that was interrupted can already have decided to hold.
        for reason in reason.into_iter().chain(journal.reason.as_deref()) {
            block(REASONS.into_iter().find(|r| *r == reason).unwrap_or("held"));
        }
        match compared {
            Ok(()) => {}
            Err(Stop::Hold(reason)) => block(reason),
            Err(Stop::Fail(error)) => return Err(error),
        }
        let held = root.names(HELD)?;
        let held = held.iter().filter(|name| name.ends_with(".json")).count();
        let mut result = Preview {
            phase: journal.phase,
            compatible: false,
            blockers: Vec::new(),
            rooms: 0,
            remembered_messages: 0,
            retries: 0,
            failed_rooms: 0,
            files_pending: 0,
            requests_pending: root.names(PENDING)?.len(),
            requests_done: seen.done_files,
            requests_held: held + root.names(CLAIMED)?.len(),
            // Damage is already one of the conditions.
            sends_uncertain: seen.uncertain(),
            unknown_fields: 0,
        };
        if let Some((saved, _)) = &seen.checkpoint {
            result.rooms = saved.rooms.len();
            result.remembered_messages = saved.dedupe.rings.values().map(Vec::len).sum();
            result.retries = saved.dedupe.retry.values().map(Vec::len).sum();
            result.failed_rooms = saved.failures.len();
            result.unknown_fields = saved.extra.len();
            let pending = seen
                .manifest()
                .and_then(|manifest| files::inspect(saved.file_claims.as_ref(), &manifest));
            if let Some(pending) = lasting(pending)? {
                result.files_pending = pending;
            }
        }
        result.compatible = blockers.is_empty();
        result.blockers = blockers;
        Ok(result)
    }
}

/// Whether the newest request that no run applied asks for a pause. One that
/// cannot be read counts as a pause, which is the safe choice.
fn pausing(dir: &File) -> bool {
    [REQUEST, TAKEN]
        .into_iter()
        .find_map(|name| request(dir, name).unwrap_or(Some(true)))
        .unwrap_or(false)
}

fn halt(manager: &mut impl ServiceManager, role: Role) -> Result<()> {
    let unloaded = manager.unload(role);
    let stopped = manager.stop(role);
    unloaded.and(stopped)?;
    if manager.status(role)?.quiet() {
        Ok(())
    } else {
        Err(Error::Incumbent)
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

/// Read-only. Takes no lock and creates no binding, journal or directory.
pub fn preview(root: &Path, manager: &impl ServiceManager) -> Result<Preview> {
    Gate::open(root, manager, false)?.preview(manager)
}

/// As `preview`, for a collection instead of a change of owner: a batch that
/// the new relay did not finish is its own to complete.
pub fn preview_collection(root: &Path, manager: &impl ServiceManager) -> Result<Preview> {
    let gate = Gate::open(root, manager, false)?;
    let seen = gate.reading()?;
    if gate.journal.phase != Phase::Active {
        return gate.look(manager, &seen);
    }
    // Only a recording can be collected. A live root has no reader yet.
    let ready = gate.relay_ready(&seen).and_then(|relay| {
        let ticks = relay.config.ticks().map(drop);
        ticks.map_err(because("relay_config"))
    });
    gate.report(manager, &seen, ready)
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
    let mut gate = Gate::open(root, manager, true)?;
    match gate.journal.phase {
        Phase::Legacy | Phase::RolledBack => {
            let seen = gate.take()?;
            if !gate.look(manager, &seen)?.compatible {
                return Err(Error::Blocked);
            }
            // This reading is accepted. The next one may not fall behind it,
            // and a refusal from here on has a record to hold with.
            let (_, evidence) = gate.compare(Role::Achan, &seen)?;
            gate.raise(&evidence);
            gate.claim(&seen);
            gate.journal.services = Some(gate.pair.clone());
            step("previewed")?;
        }
        // The files can have changed since the preview. What cannot start is not
        // stopped or disabled either. A rollback stops both all the same. What
        // the copies prove by now is saved first, and so is what they lost.
        Phase::TakingOver => {
            let seen = gate.take()?;
            if !gate.sound(&seen) {
                gate.journal.reason = Some("send_evidence".into());
                gate.save()?;
            }
            for role in [Role::Legacy, Role::Achan] {
                if !manager.status(role)?.trusted {
                    return Err(Error::Blocked);
                }
            }
        }
        _ => return Err(Error::Conflict),
    }
    let accepted = gate.accept(Role::Achan)?;
    gate.enter(Phase::TakingOver)?;
    step("journal")?;
    gate.stop_all(manager)?;
    step("sending_off")?;
    gate.root.hold(&mut || Ok(()))?;
    step("requests_held")?;
    // The old relay may have worked since the preview. Read its final state.
    if let Some(reason) = gate.journal.reason.clone() {
        let held = gate.stay_held(manager, &reason);
        // An error from before the stop still comes first.
        accepted?;
        return held;
    }
    let need = match gate.settled(manager, Role::Achan, accepted) {
        Ok(need) => need,
        Err(Stop::Hold(reason)) => return gate.stay_held(manager, reason),
        Err(Stop::Fail(error)) => return Err(error),
    };
    gate.transfer(need, step)?;
    gate.start(manager, Role::Achan)?;
    step("achan_started")?;
    let done = gate.finish(manager, Role::Achan)?;
    step("active")?;
    Ok(done)
}

/// One explicit collection-only run by the new owner.
pub fn collect(root: &Path, manager: &mut impl ServiceManager) -> Result<Health> {
    collect_noted(root, manager, &mut false)
}

/// Like `collect`. `began` becomes true before the first possible change of a
/// file or a service, so after an error `false` means that nothing changed.
pub fn collect_noted(
    root: &Path,
    manager: &mut impl ServiceManager,
    began: &mut bool,
) -> Result<Health> {
    collect_checked(root, manager, &mut |_| {
        *began = true;
        Ok(())
    })
}

fn collect_checked(
    root: &Path,
    manager: &mut impl ServiceManager,
    step: &mut impl FnMut(&str) -> Result<()>,
) -> Result<Health> {
    let mut gate = Gate::open(root, manager, true)?;
    // Achan never sends, and nothing else may while it owns the bus. This
    // comes before every refusal once the rehearsal has begun.
    let [legacy, achan] = [manager.status(Role::Legacy)?, manager.status(Role::Achan)?];
    let active = gate.journal.phase == Phase::Active;
    if gate.journal.record.is_some() && (achan.sending || active && legacy.sending) {
        step("began")?;
        return gate.guarded(manager, Err(Stop::Hold("sending_on")));
    }
    if !active || !achan.running {
        return Err(Error::Blocked);
    }
    let locks = gate.root.relay_locks()?;
    // The first reading may already save what it proves.
    step("began")?;
    let seen = gate.take()?;
    let ready = gate
        .verify(manager, Role::Achan, &seen)
        .and_then(|evidence| {
            let relay = gate.relay_ready(&seen)?;
            let (path, dir) = (gate.root.relay_path(), &gate.root.relay.root);
            let session = Session::adopt(&path, dir, locks, false, relay.config.is_live())
                .map_err(|(error, _)| match error {
                    Error::Marker => Stop::Hold("relay_marker"),
                    error => because("forward_state")(error),
                })?;
            gate.raise(&evidence);
            Ok((session, relay))
        });
    let (session, mut relay) = match ready {
        Ok(ready) => ready,
        // Contention or a failed read changes nothing. Older evidence must
        // not stay under a running owner.
        Err(Stop::Fail(error)) if repeatable(&error) => return Err(error),
        Err(stop) => return gate.guarded(manager, Err(stop)),
    };
    // Refused before the journal is written again.
    relay.config.ticks()?;
    gate.save()?;
    step("checked")?;
    let (config, state) = (&relay.config, &mut relay.state);
    apply(config, state, Some(&session), RelayAction::Resume)?;
    step("resumed")?;
    // Only now can a cycle be published that is achan's own.
    gate.journal.resumed = true;
    gate.save()?;
    let result = apply(config, state, Some(&session), RelayAction::Run);
    step("ran")?;
    // A failed run can also have saved new state.
    let found = gate.take().map_err(Stop::from).and_then(|seen| {
        gate.clear(manager, Role::Achan, &seen)?;
        Ok((gate.relay(&seen)?, seen))
    });
    let seen = match found {
        Ok((Relay::Found(found), seen)) if gate.reached(&found.evidence) => {
            gate.published(&found, &seen).and_then(|()| {
                gate.raise(&found.evidence);
                Ok(gate.save()?)
            })
        }
        Ok(_) => Err(Stop::Hold("forward_state")),
        Err(stop) => Err(stop),
    };
    let seen = match seen {
        Err(Stop::Fail(error)) if repeatable(&error) => Err(error),
        seen => gate.guarded(manager, seen),
    };
    // The run's own error comes first.
    let health = result?;
    seen?;
    step("recorded")?;
    Ok(health)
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
    let mut gate = Gate::open(root, manager, true)?;
    if matches!(gate.journal.phase, Phase::Legacy | Phase::RolledBack) {
        return Err(Error::Conflict);
    }
    let accepted = gate.accept(Role::Legacy)?;
    gate.enter(Phase::RollingBack)?;
    step("journal")?;
    gate.stop_all(manager)?;
    step("sending_off")?;
    gate.root.hold(&mut || Ok(()))?;
    step("requests_held")?;
    if let Some(reason) = gate.journal.reason.clone() {
        let held = gate.stay_held(manager, &reason);
        // An error from before the stop still comes first.
        accepted?;
        return held;
    }
    match gate.settled(manager, Role::Legacy, accepted) {
        Ok(need) => gate.transfer(need, step)?,
        Err(Stop::Hold(reason)) => return gate.stay_held(manager, reason),
        Err(Stop::Fail(error)) => return Err(error),
    }
    // Verify with everything stopped, immediately before the restart. From
    // here the published status can be the old relay's.
    gate.root.force_off()?;
    gate.journal.resumed = false;
    gate.save()?;
    step("verified_off")?;
    gate.start(manager, Role::Legacy)?;
    step("legacy_started")?;
    let late = gate.root.hold(&mut || Ok(()));
    gate.guarded(manager, late.map_err(Stop::from))?;
    step("late_requests_held")?;
    let done = gate.finish(manager, Role::Legacy)?;
    step("rolled_back")?;
    Ok(done)
}

#[cfg(test)]
#[path = "../tests/fake.rs"]
mod fake;

#[cfg(test)]
#[path = "../tests/service.rs"]
mod bound;
