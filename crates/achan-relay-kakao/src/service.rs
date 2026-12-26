//! Two named services of the caller's own login session, reached through a
//! tool that the caller passes in. No source file names that tool, and no
//! action reaches a service that the binding does not name.
use super::*;
use std::{ffi::OsStr, fs, io, os::unix::fs::OpenOptionsExt};

#[cfg(target_os = "macos")]
#[path = "host.rs"]
pub(super) mod host;

const BINDING: &str = "achan-service-binding/v1";
/// The tool's answer when it does not know a service.
const UNKNOWN: i32 = 113;

/// A process of this user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    /// Tells a restarted process from the one before it.
    pub start: u64,
    /// Its executable. `None` if the system could not name the file.
    pub path: Option<PathBuf>,
    /// The start of the executable's file name.
    pub name: String,
}

/// What a bound manager needs from the machine. Tests pass a fake.
pub trait Machine {
    fn uid(&self) -> u32;
    /// Run the service tool, within a time limit, and return its exit code.
    /// Its output is never read.
    fn tool(&self, args: &[&OsStr]) -> Result<i32>;
    /// Every running process of this user, except the calling one.
    fn processes(&self) -> Result<Vec<Process>>;
    /// Wait before another look. `false` once the time for `looks` is used up.
    fn wait(&self, looks: u32) -> bool;
}

/// One relay as the operator verified it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bound {
    service: String,
    definition: PathBuf,
    definition_sha256: String,
    program: PathBuf,
    program_sha256: String,
    driver: PathBuf,
    driver_sha256: String,
}

impl Bound {
    fn files(&self) -> [(&Path, &str); 3] {
        [
            (&self.definition, &self.definition_sha256),
            (&self.program, &self.program_sha256),
            (&self.driver, &self.driver_sha256),
        ]
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    schema: String,
    legacy: Bound,
    achan: Bound,
}

impl Binding {
    fn valid(&self) -> bool {
        let both = [&self.legacy, &self.achan];
        let mut paths = BTreeSet::new();
        self.schema == BINDING
            && self.legacy.service != self.achan.service
            && both.iter().all(|bound| named(&bound.service))
            && both
                .iter()
                .flat_map(|bound| bound.files())
                .all(|(path, digest)| {
                    path.is_absolute()
                        && fingerprint(&format!("sha256:{digest}"))
                        && paths.insert(path)
                })
    }

    fn role(&self, role: Role) -> &Bound {
        match role {
            Role::Legacy => &self.legacy,
            Role::Achan => &self.achan,
        }
    }
}

/// A name can neither leave its domain nor look like an option.
fn named(service: &str) -> bool {
    !service.is_empty()
        && !service.starts_with(['-', '.'])
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The exact file, unchanged. A missing, linked or other file is not trusted.
/// One that cannot be read is an error.
fn unchanged((path, digest): (&Path, &str)) -> Result<bool> {
    let found = path.canonicalize().and_then(|real| {
        if real != path {
            return Ok(None);
        }
        let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
        let mut options = fs::OpenOptions::new();
        let mut file = options.read(true).custom_flags(flags as i32).open(path)?;
        if !file.metadata()?.is_file() {
            return Ok(None);
        }
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash)?;
        Ok(Some(format!("{:x}", hash.finalize())))
    });
    match found {
        Ok(found) => Ok(found.as_deref() == Some(digest)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The old relay's process that this manager started with sending off.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Instance {
    pid: i32,
    start: u64,
}

/// Moves two bound services and nothing else. It sends no signal, and takes a
/// fact that it cannot read as an error.
pub struct BoundManager<M> {
    pub(super) root: Root,
    binding: Binding,
    pub(super) machine: M,
}

impl<M: Machine> BoundManager<M> {
    /// Reads the binding once. A later change to that file has no effect.
    pub fn open(root: &Path, binding: &Path, machine: M) -> Result<Self> {
        let root = Root::open(root)?;
        let bytes = fs::read(binding).map_err(|_| Error::ServiceBinding)?;
        let binding: Binding = serde_json::from_slice(&bytes).map_err(|_| Error::ServiceBinding)?;
        if !binding.valid() || machine.uid() == 0 {
            return Err(Error::ServiceBinding);
        }
        Ok(Self {
            root,
            binding,
            machine,
        })
    }

    fn domain(&self) -> String {
        format!("gui/{}", self.machine.uid())
    }

    /// The tool's arguments for one action.
    fn args(&self, action: &str, role: Role) -> Vec<PathBuf> {
        let (domain, bound) = (self.domain(), self.binding.role(role));
        if action == "bootstrap" {
            return vec![action.into(), domain.into(), bound.definition.clone()];
        }
        vec![action.into(), format!("{domain}/{}", bound.service).into()]
    }

    /// The tool's arguments, in order, for a change that ends with one relay
    /// started, or for a hold, which starts none. Looks are left out, and a
    /// service that is not loaded is not removed.
    pub fn plan(&self, start: Option<Role>) -> Vec<Vec<PathBuf>> {
        let stops = [Role::Achan, Role::Legacy].map(|role| (["disable", "bootout"], role));
        let start = start.map(|role| (["enable", "bootstrap"], role));
        let steps = stops.into_iter().chain(start);
        steps
            .flat_map(|(actions, role)| actions.map(|action| self.args(action, role)))
            .collect()
    }

    fn act(&self, action: &str, role: Role) -> Result<i32> {
        let args = self.args(action, role);
        let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
        self.machine.tool(&args)
    }

    fn done(&self, action: &str, role: Role) -> Result<()> {
        match self.act(action, role)? {
            0 => Ok(()),
            _ => Err(Error::Service),
        }
    }

    fn loaded(&self, role: Role) -> Result<bool> {
        match self.act("print", role)? {
            0 => Ok(true),
            UNKNOWN => Ok(false),
            _ => Err(Error::Service),
        }
    }

    /// The running copies of a bound executable.
    fn copies(processes: &[Process], file: &Path) -> Result<Vec<Instance>> {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let mut found = Vec::new();
        for process in processes {
            match &process.path {
                Some(path) if path == file => found.push(Instance {
                    pid: process.pid,
                    start: process.start,
                }),
                // It may be this one.
                None if name.starts_with(&process.name) => return Err(Error::Service),
                _ => {}
            }
        }
        Ok(found)
    }

    fn running(&self, role: Role) -> Result<[Vec<Instance>; 2]> {
        let bound = self.binding.role(role);
        let processes = self.machine.processes()?;
        Ok([
            Self::copies(&processes, &bound.program)?,
            Self::copies(&processes, &bound.driver)?,
        ])
    }

    /// Whether the running old relay may send. Only the one process that this
    /// manager started with the setting off cannot, while it stays off.
    fn may_send(&self, copies: &[Instance]) -> Result<bool> {
        let known: Option<Instance> = match self.root.load(RUNNING) {
            Err(Error::Storage) => return Err(Error::Storage),
            known => known.unwrap_or(None),
        };
        let off = match self.root.sending() {
            Err(Error::Storage) => return Err(Error::Storage),
            on => on == Ok(false),
        };
        Ok(!(off && known.is_some() && copies.len() == 1 && copies.first() == known.as_ref()))
    }
}

impl<M: Machine> ServiceManager for BoundManager<M> {
    fn dir(&self) -> &File {
        &self.root.dir
    }

    fn status(&self, role: Role) -> Result<Status> {
        let loaded = self.loaded(role)?;
        let [programs, drivers] = self.running(role)?;
        let running = !programs.is_empty();
        let sending = running
            && match role {
                Role::Legacy => self.may_send(&programs)?,
                // A running achan reads its switch again for every request.
                Role::Achan => match self.root.queue_on() {
                    Err(Error::Storage) => return Err(Error::Storage),
                    on => on.unwrap_or(true),
                },
            };
        let mut trusted = true;
        for file in self.binding.role(role).files() {
            trusted &= unchanged(file)?;
        }
        Ok(Status {
            loaded,
            running,
            driver_active: !drivers.is_empty(),
            sending,
            always_respawns: running && !loaded,
            trusted,
        })
    }

    /// Only a later look counts, never the answer to the removal.
    fn unload(&mut self, role: Role) -> Result<()> {
        // A service that stays enabled comes back with the next login.
        let disabled = self.done("disable", role);
        if self.loaded(role)? {
            self.act("bootout", role)?;
            let mut looks = 0;
            while self.loaded(role)? {
                looks += 1;
                if !self.machine.wait(looks) {
                    return Err(Error::Incumbent);
                }
            }
        }
        disabled
    }

    /// Waits for the processes to end. The gate refuses to go on with one left.
    fn stop(&mut self, role: Role) -> Result<()> {
        let mut looks = 0;
        loop {
            let [programs, drivers] = self.running(role)?;
            if programs.is_empty() && drivers.is_empty() {
                break;
            }
            looks += 1;
            if !self.machine.wait(looks) {
                return Ok(());
            }
        }
        if role == Role::Legacy && !self.loaded(role)? {
            departed(&self.root)?;
        }
        Ok(())
    }

    fn start(&mut self, role: Role) -> Result<()> {
        let Some(sending) = admit(self, &self.root, role)? else {
            return Ok(());
        };
        self.done("enable", role)?;
        self.done("bootstrap", role)?;
        if !self.loaded(role)? {
            return Err(Error::Service);
        }
        let mut looks = 0;
        let programs = loop {
            let [programs, _] = self.running(role)?;
            if !programs.is_empty() {
                break programs;
            }
            looks += 1;
            if !self.machine.wait(looks) {
                return Err(Error::Incumbent);
            }
        };
        if role == Role::Legacy && !sending {
            self.root.store(RUNNING, &programs.first())?;
        }
        Ok(())
    }
}
