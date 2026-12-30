//! Calls one helper program that reads the app's screen, one room at a time.
//! The protocol is a draft that only the fake helper in the tests speaks.
//! There is no call that sends, saves, expands or types anything.
use crate::{Error, Result, cycle::rollback::hashed, storage::Object};
use rustix::{
    io::Errno,
    process::{
        Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    ffi::OsString,
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, sleep},
    time::{Duration, Instant},
};

pub use crate::cycle::Pin;

const PROTOCOL: &str = "achan-kakao-helper/v0-draft";
const SHORT: Duration = Duration::from_secs(10);
const OPEN: Duration = Duration::from_secs(90);
const READ: Duration = Duration::from_secs(60);
const LINE: usize = 4096;
/// The converter's limit for a dump, doubled by escapes, and its envelope.
const DUMP: usize = 2 * 1024 * 1024 + LINE;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer<T> {
    protocol: String,
    action: String,
    result: Object<T>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    error: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    version: String,
    accessibility: bool,
    automation: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    running: bool,
    locked: bool,
    protected_dialog: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Opened {
    window_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dumped {
    window_id: u64,
    scan_id: u64,
    /// A document in a string, so that its bytes survive unchanged.
    dump: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Closed {
    window_id: u64,
    scan_id: u64,
}

/// What one read returned. The dump is exactly what the helper wrote and has
/// not been checked against the window or the scan.
#[derive(Debug)]
pub struct Reading {
    pub window_id: u64,
    pub scan_id: u64,
    pub dump: Vec<u8>,
}

/// A helper that was verified for one cycle. Start another for the next one.
#[derive(Debug)]
pub struct Cycle {
    path: PathBuf,
    scan: u64,
    blocked: Option<Error>,
    /// Only the foreground was lost, and no window may still be open. Only
    /// a room action reports that.
    lost: bool,
}

impl Cycle {
    /// Verify the file and its signature, then the state of the app.
    // ponytail: a file replaced after this check is not detected. Running the
    // verified bytes themselves would need a private copy of the helper, which
    // would lose the permissions that the system ties to its path.
    ///
    /// `ended` is asked before each call of the helper, since one can take
    /// long. `None` means that it said so, and that the next call was not made.
    pub fn start(pin: &Pin, ended: &mut dyn FnMut() -> bool) -> Result<Option<Self>> {
        Self::begin(pin, signed, ended)
    }

    fn begin(
        pin: &Pin,
        signed: fn(&Path, &str) -> Result<()>,
        ended: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Self>> {
        let real = pin.path.canonicalize().map_err(|_| Error::Helper)?;
        // Paths compare by component, which hides a second spelling of one.
        if real.as_os_str() != pin.path.as_os_str()
            || !pin.formed()
            || hashed(&pin.path).map_err(|_| Error::Helper)?.as_ref() != Some(&pin.sha256)
        {
            return Err(Error::Helper);
        }
        signed(&pin.path, &pin.requirement)?;
        let mut cycle = Self {
            path: pin.path.clone(),
            scan: 0,
            blocked: None,
            lost: false,
        };
        if ended() {
            return Ok(None);
        }
        let check: Check = cycle.ask("check", None, SHORT, LINE)?;
        if check.version != pin.version {
            return Err(Error::Helper);
        }
        if !check.accessibility || !check.automation {
            return Err(Error::Permission);
        }
        if ended() {
            return Ok(None);
        }
        let status: Status = cycle.ask("status", None, SHORT, LINE)?;
        if status.protected_dialog {
            return Err(Error::Protected);
        }
        if !status.running || status.locked {
            return Err(Error::Screen);
        }
        Ok(Some(cycle))
    }

    /// The failure after which this cycle opens no other room.
    pub fn blocked(&self) -> Option<Error> {
        self.blocked
    }

    /// Whether a new start may open the same room again.
    pub(crate) fn lost(&self) -> bool {
        self.lost
    }

    /// Keep the scan order of the cycle that this one replaces.
    pub(crate) fn follow(self, last: &Self) -> Self {
        Self {
            scan: last.scan,
            ..self
        }
    }

    /// Open the only room with exactly this title. `Selection` is final for
    /// this room alone. Any other failure of the helper blocks the cycle.
    pub fn open(&mut self, title: &str) -> Result<Room<'_>> {
        self.ready()?;
        if title.len() > 256 || title.trim().is_empty() || title.contains(char::is_control) {
            return Err(Error::Invalid);
        }
        let opened = self
            .ask("open", Some(format!("--title={title}")), OPEN, LINE)
            .and_then(|Opened { window_id }| match window_id {
                0 => Err(Error::Helper),
                id => Ok(id),
            });
        let window = self.settle(opened)?;
        Ok(Room {
            cycle: self,
            window,
            closed: false,
        })
    }

    fn ready(&self) -> Result<()> {
        self.blocked.map_or(Ok(()), Err)
    }

    /// Only a room that could not be opened leaves the cycle usable. The first
    /// failure stays.
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = result
            && error != Error::Selection
        {
            self.blocked.get_or_insert(error);
        }
        result
    }

    /// The same window as before, seen in a later scan than any other.
    fn same(&mut self, window: u64, answered: u64, scan: u64) -> Result<u64> {
        if answered != window || scan <= self.scan {
            return Err(Error::Helper);
        }
        self.scan = scan;
        Ok(scan)
    }

    fn ask<T: DeserializeOwned>(
        &mut self,
        action: &str,
        option: Option<String>,
        limit: Duration,
        cap: usize,
    ) -> Result<T> {
        let args: Vec<_> = [action.into()]
            .into_iter()
            .chain(option.map(OsString::from))
            .collect();
        let (success, bytes) = call(&self.path, &args, limit, cap)?;
        // One object on one line. A list could pass for a struct.
        let line = bytes
            .strip_suffix(b"\n")
            .filter(|line| line.trim_ascii_start().starts_with(b"{") && !line.contains(&b'\n'))
            .ok_or(Error::Helper)?;
        if !success {
            let (reason, lost) = refusal(action, line);
            self.lost |= lost && self.blocked.is_none();
            return Err(reason);
        }
        let answer: Answer<T> = serde_json::from_slice(line).map_err(|_| Error::Helper)?;
        if answer.protocol != PROTOCOL || answer.action != action {
            return Err(Error::Helper);
        }
        Ok(answer.result.0)
    }
}

/// The one open room of a cycle. It is closed when it goes out of scope.
#[derive(Debug)]
pub struct Room<'a> {
    cycle: &'a mut Cycle,
    window: u64,
    closed: bool,
}

impl Room<'_> {
    pub fn read(&mut self) -> Result<Reading> {
        self.cycle.ready()?;
        let option = Some(format!("--window={}", self.window));
        let read = self
            .cycle
            .ask("read", option, READ, DUMP)
            .and_then(|read: Dumped| {
                let scan_id = self.cycle.same(self.window, read.window_id, read.scan_id)?;
                Ok(Reading {
                    window_id: self.window,
                    scan_id,
                    dump: read.dump.into(),
                })
            });
        self.cycle.settle(read)
    }

    /// Close the room and return the scan that last confirmed its window.
    pub fn close(mut self) -> Result<u64> {
        self.shut()
    }

    /// Tried once, even in a blocked cycle.
    fn shut(&mut self) -> Result<u64> {
        self.closed = true;
        let option = Some(format!("--window={}", self.window));
        let closed = self
            .cycle
            .ask("close", option, SHORT, LINE)
            .and_then(|closed: Closed| {
                self.cycle
                    .same(self.window, closed.window_id, closed.scan_id)
            });
        // The window may still be open, so nothing else is opened after it.
        self.cycle.lost &= closed.is_ok();
        self.cycle.settle(closed)
    }
}

impl Drop for Room<'_> {
    fn drop(&mut self) {
        if !self.closed {
            // A failure stays in the cycle.
            let _ = self.shut();
        }
    }
}

/// The tag decides. The text behind it can name a room and is dropped. Once a
/// room is open, no failure is about the room alone. The second value tells
/// whether the app lost the foreground.
fn refusal(action: &str, line: &[u8]) -> (Error, bool) {
    let Ok(Failure { error }) = serde_json::from_slice(line) else {
        return (Error::Helper, false);
    };
    match error.split_once(' ').map_or(error.as_str(), |(tag, _)| tag) {
        "[AMBIGUOUS]" | "[NOT_FOUND]" | "[REFUSED]" if action == "open" => {
            (Error::Selection, false)
        }
        "[NOT_FRONTMOST]" => (Error::Screen, true),
        "[WINDOW_NOT_READY]" => (Error::Screen, false),
        _ => (Error::Helper, false),
    }
}

/// The system's own check of the signature. The helper has no say in it.
#[cfg(target_os = "macos")]
fn signed(path: &Path, requirement: &str) -> Result<()> {
    verify(Path::new("/usr/bin/codesign"), path, requirement)
}

#[cfg(any(test, target_os = "macos"))]
fn verify(codesign: &Path, path: &Path, requirement: &str) -> Result<()> {
    let args = [
        "--verify".into(),
        "--strict".into(),
        format!("-R={requirement}").into(),
        path.into(),
    ];
    match call(codesign, &args, SHORT, LINE)? {
        (true, _) => Ok(()),
        _ => Err(Error::Helper),
    }
}

#[cfg(not(target_os = "macos"))]
fn signed(_: &Path, _: &str) -> Result<()> {
    Err(Error::Helper)
}

/// Whether the program succeeded, and all it wrote, within both limits. It
/// gets no shell, environment or input. Whatever is left of its process group
/// is ended. A program that a signal ended has no say in what that means.
fn call(program: &Path, args: &[OsString], limit: Duration, cap: usize) -> Result<(bool, Vec<u8>)> {
    let kill = |group| kill_process_group(group, Signal::KILL);
    call_with(program, args, limit, cap, kill)
}

/// `kill` ends the group. A test replaces it with a refusal.
fn call_with(
    program: &Path,
    args: &[OsString],
    limit: Duration,
    cap: usize,
    kill: impl FnOnce(Pid) -> rustix::io::Result<()>,
) -> Result<(bool, Vec<u8>)> {
    let end = Instant::now() + limit;
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| Error::Helper)?;
    let output = child.stdout.take().ok_or(Error::Helper)?;
    let (sender, receiver) = mpsc::channel();
    // Read while it runs, or a full pipe would stop it. Not joined, because a
    // process that left the group could hold the pipe for longer.
    let reader = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let read = output.take(cap as u64 + 1).read_to_end(&mut bytes);
        let _ = sender.send(read.map(|_| bytes));
    });
    let left = end.saturating_duration_since(Instant::now());
    let answer = match reader.map(|_| receiver.recv_timeout(left)) {
        Ok(Ok(Ok(bytes))) if bytes.len() <= cap && ended(&child, end) => Some(bytes),
        _ => None,
    };
    // Not waited for yet, so the number still belongs to this child.
    let group = Pid::from_child(&child);
    let killed = kill(group);
    if answer.is_none() && child.kill().is_err() {
        // It cannot be stopped, so its end is not waited for either.
        return Err(Error::Helper);
    }
    let code = child.wait().map_err(|_| Error::Helper)?.code();
    match (answer, code) {
        (Some(bytes), Some(code)) if gone(killed, group) => Ok((code == 0, bytes)),
        _ => Err(Error::Helper),
    }
}

/// Whether no process is left that refused the signal. macOS also refuses it
/// when only the exited leader is left, so look again once that is waited for.
// ponytail: a signal that reached a part of the group counts as sent. Listing
// the members would find the rest, if a helper ever starts such a process.
fn gone(killed: rustix::io::Result<()>, group: Pid) -> bool {
    killed.is_ok() || test_kill_process_group(group) == Err(Errno::SRCH)
}

/// Whether the child has ended by `end`. It is left to be waited for.
fn ended(child: &Child, end: Instant) -> bool {
    let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(Pid::from_child(child)), look) {
            // This look can itself come too late.
            Ok(Some(_)) => return Instant::now() <= end,
            Ok(None) if Instant::now() < end => sleep(Duration::from_millis(5)),
            _ => return false,
        }
    }
}

#[cfg(test)]
#[path = "../tests/helper.rs"]
pub(crate) mod tests;
