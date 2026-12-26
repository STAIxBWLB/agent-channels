//! Launch one bound program per page. It receives no arguments beyond the
//! protocol, no workspace path and only the environment its kind allows.
use super::{DENIED, EXPIRED, INVALID, PAGE, STDERR, bounded, named_read};
use achan_core::io::{
    read::{Error, ReadPlan, Result},
    transport::{self, Program},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) struct Bound {
    root: PathBuf,
    program: RefCell<Option<Program>>,
    // One command uses one binding per account and operation throughout.
    pinned: RefCell<BTreeMap<[String; 3], String>>,
}

impl Bound {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            // An unusable root is refused by the reader before any lookup.
            root: root.canonicalize().unwrap_or_else(|_| root.to_owned()),
            program: RefCell::default(),
            pinned: RefCell::default(),
        }
    }

    pub(super) fn ready(&self, plan: &ReadPlan) -> Result<()> {
        self.program.take();
        if !named_read(plan.provider(), plan.operation()) {
            return Err(Error::Unsupported);
        }
        let program = transport::resolve(
            &self.root,
            plan.provider(),
            plan.account(),
            plan.operation(),
        )?;
        let key = [plan.provider(), plan.account(), plan.operation()].map(str::to_owned);
        let mut pinned = self.pinned.borrow_mut();
        if pinned
            .entry(key)
            .or_insert_with(|| program.identity().to_owned())
            != program.identity()
        {
            return Err(Error::BindingChanged);
        }
        self.program.replace(Some(program));
        Ok(())
    }

    pub(super) fn run(&self, plan: &ReadPlan) -> Result<Vec<u8>> {
        let program = self.program.take().ok_or(Error::Unbound)?;
        launch(&program, plan.request(), false)
    }
}

#[cfg(not(unix))]
pub(crate) fn launch(_: &Program, _: Vec<u8>, _: bool) -> Result<Vec<u8>> {
    Err(Error::UnsupportedRuntime)
}

#[cfg(unix)]
pub(crate) fn launch(program: &Program, request: Vec<u8>, require_input: bool) -> Result<Vec<u8>> {
    use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
    use std::{
        io::Write,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    let deadline = Instant::now() + program.timeout();
    let mut child = Command::new(program.path())
        .arg("--achan-transport-v1")
        .env_clear()
        .envs(program.env().iter().map(|(key, value)| (key, value)))
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Error::Runner)?;
    let pid = Pid::from_child(&child);
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());

    // Detached readers with a deadline. A descendant that keeps a pipe open
    // cannot extend the call.
    let result = (|| {
        let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else {
            return Err(Error::Runner);
        };
        let (output, bytes) = mpsc::channel();
        let (errors, diagnostics) = mpsc::channel();
        // A program may answer without reading its request. Its page is still
        // checked against the requested identity.
        let spawn = |work: Box<dyn FnOnce() + Send>| {
            thread::Builder::new()
                .spawn(work)
                .map(drop)
                .map_err(|_| Error::Runner)
        };
        let (sent, written) = mpsc::channel();
        spawn(Box::new(move || drop(sent.send(stdin.write_all(&request)))))?;
        spawn(Box::new(move || drop(output.send(bounded(stdout, PAGE)))))?;
        spawn(Box::new(move || drop(errors.send(bounded(stderr, STDERR)))))?;
        // Observe the exit without reaping, so the group ID stays reserved
        // until every remaining descendant has been signalled.
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        while waitid(WaitId::Pid(pid), options)
            .map_err(|_| Error::Runner)?
            .is_none()
        {
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = kill_process_group(pid, Signal::KILL);
        let left = || deadline.saturating_duration_since(Instant::now());
        if require_input {
            written
                .recv_timeout(left())
                .map_err(|_| Error::Timeout)?
                .map_err(|_| Error::Runner)?;
        }
        let bytes = bytes.recv_timeout(left()).map_err(|_| Error::Timeout)?;
        let diagnostics = diagnostics
            .recv_timeout(left())
            .map_err(|_| Error::Timeout)?;
        Ok((bytes, diagnostics))
    })();
    if result.is_err() {
        let _ = kill_process_group(pid, Signal::KILL);
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| Error::Runner)?;
    let (bytes, diagnostics) = result?;
    let (bytes, diagnostics) = (bytes?, diagnostics?);
    match status.code().and_then(|n| u8::try_from(n).ok()) {
        Some(0) if diagnostics.is_empty() => Ok(bytes),
        Some(DENIED) => Err(Error::ResourceDenied),
        Some(EXPIRED) => Err(Error::SessionExpired),
        Some(INVALID) => Err(Error::Invalid),
        _ => Err(Error::Runner),
    }
}
