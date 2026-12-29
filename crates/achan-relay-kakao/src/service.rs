//! Two named services of the caller's own login session, reached through a
//! tool that the caller passes in. No source file names that tool, and no
//! action reaches a service that the binding does not name.
use super::*;
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    cell::Cell,
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    time::Duration,
};

#[cfg(target_os = "macos")]
#[path = "host.rs"]
pub(super) mod host;

const BINDING: &str = "achan-service-binding/v1";
/// The tool's answer when it does not know a service.
const UNKNOWN: i32 = 113;
/// The longest that one call of the tool may take.
pub(super) const LIMIT: Duration = Duration::from_secs(10);
/// The longest wait for a change to show, with every look in it. A program
/// that is told to stop gets some seconds before the system ends it by force.
/// The same command can always be repeated.
pub(super) const WAIT: Duration = Duration::from_secs(30);
/// Far more than a definition needs.
pub(super) const DEFINITION: u64 = 1 << 20;
/// The system refuses a definition with more than 511 arrays and dictionaries
/// inside each other.
const DEPTH: usize = 500;

/// A process of this user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    /// Tells a restarted process from the one before it.
    pub start: u64,
    /// Its executable. `None` if the system could not name the file.
    pub path: Option<PathBuf>,
    /// The start of the executable's file name. A cut can split a character.
    pub name: Vec<u8>,
}

/// What a bound manager needs from the machine. Tests pass a fake.
pub trait Machine {
    fn uid(&self) -> u32;
    /// Run the service tool, within `limit`, and return its exit code. Its
    /// output is never read.
    fn tool(&self, args: &[&OsStr], limit: Duration) -> Result<i32>;
    /// Every running process of this user, except the calling one.
    fn processes(&self) -> Result<Vec<Process>>;
    /// A clock that never goes back.
    fn now(&self) -> Duration;
    /// Wait a moment before another look.
    fn pause(&self);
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

/// The file at exactly this path. A missing, linked or other file is `None`.
fn exact(path: &Path) -> Result<Option<File>> {
    let found = path.canonicalize().and_then(|real| {
        if real != path {
            return Ok(None);
        }
        let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits();
        let mut options = fs::OpenOptions::new();
        let file = options.read(true).custom_flags(flags as i32).open(path)?;
        Ok(file.metadata()?.is_file().then_some(file))
    });
    match found {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        found => Ok(found?),
    }
}

/// The SHA-256 of the file at exactly this path, if there is one.
pub(crate) fn hashed(path: &Path) -> Result<Option<String>> {
    let Some(mut file) = exact(path)? else {
        return Ok(None);
    };
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(Some(format!("{:x}", hash.finalize())))
}

/// Whether the files are still the verified ones, and the definition starts
/// the bound program. A file that cannot be read is an error.
fn trusted(bound: &Bound) -> Result<bool> {
    let [(definition, digest), files @ ..] = bound.files();
    let Some(file) = exact(definition)? else {
        return Ok(false);
    };
    // The bytes that are checked are the bytes that are read.
    let mut bytes = Vec::new();
    file.take(DEFINITION + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > DEFINITION || sha(&bytes) != digest || !defines(&bytes, bound) {
        return Ok(false);
    }
    for (path, digest) in files {
        if hashed(path)?.as_deref() != Some(digest) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether an XML definition names the bound service and starts exactly the
/// bound program. The digest alone does not say what the file starts.
fn defines(bytes: &[u8], bound: &Bound) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    // The system has a reader of its own. What the two could read differently is
    // refused as it is written, and no definition needs it: another encoding,
    // an instruction, a CDATA section, a character by its number, an empty
    // prefix, a carriage return, a byte order mark that is not the first
    // character, a comment without content, and a document type with
    // declarations or a `>` in a name.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let body = match text.split_once("?>") {
        Some((head, body)) if text.starts_with("<?xml") => {
            let head = head.to_ascii_lowercase();
            let version = r#"<?xml version="1.0""#;
            if head != version && head != format!(r#"{version} encoding="utf-8""#) {
                return false;
            }
            body
        }
        _ => text,
    };
    let known = |rest: &str| {
        let kind = rest.split('>').next().unwrap_or_default();
        rest.starts_with("--")
            || kind.starts_with("DOCTYPE")
                && !kind.contains(['[', '\''])
                && kind.matches('"').count().is_multiple_of(2)
    };
    let odd = [
        "<?", "&#", "</:", "\r", "\u{feff}", "<!-->", "<!--->", "<!---->",
    ];
    if odd.iter().any(|odd| body.contains(odd)) || !body.split("<!").skip(1).all(known) {
        return false;
    }
    // Every definition has a document type.
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let Ok(document) = Document::parse_with_options(text, options) else {
        return false;
    };
    let root = document.root_element();
    let (true, [dict]) = (root.has_tag_name("plist"), &elements(root)[..]) else {
        return false;
    };
    // A value that the system refuses anywhere would stop the start, and that
    // comes after the other relay has stopped.
    let mut all = dict.descendants().filter(Node::is_element);
    if !dict.has_tag_name("dict")
        || !matches!(opening(root), "plist" | r#"plist version="1.0""#)
        || !spaced(root)
        || !all.all(valid)
    {
        return false;
    }
    let inside = elements(*dict);
    let pairs = inside.chunks(2).map(|pair| (pair[0].text(), pair[1]));
    let keys: BTreeMap<_, _> = pairs
        .filter_map(|(key, value)| Some((key?, value)))
        .collect();
    let string = |node: &Node| plain(*node, "string").map(str::to_owned);
    // The system wants strings here even when `Program` names the program.
    let arguments = keys.get("ProgramArguments").map(|all| elements(*all));
    let listed = arguments.as_ref().is_none_or(|all| {
        keys["ProgramArguments"].has_tag_name("array")
            && !all.is_empty()
            && all.iter().all(|one| one.has_tag_name("string"))
    });
    let first = arguments.as_ref().and_then(|all| all.first());
    let program = keys.get("Program").or(first).and_then(string);
    // Compared as text: a path would ignore a separator at its end.
    listed
        && !keys.contains_key("BundleProgram")
        && keys.get("Label").and_then(string).as_ref() == Some(&bound.service)
        && program.is_some_and(|program| bound.program.as_os_str() == program.as_str())
}

/// Whether one element is a property list value or key. Everything in it is an
/// element of its own.
fn valid(node: Node) -> bool {
    let (tag, inside) = (node.tag_name(), elements(node));
    let key = |node: &Node| node.has_tag_name("key");
    let text = plain(node, tag.name());
    // The system reads these four as they are written, without an entity. It
    // takes white space before a number and not after it.
    let bare = text.filter(|_| !source(node).contains('&'));
    let number = bare.map(str::trim_ascii_start);
    opening(node) == tag.name()
        && node.ancestors().nth(DEPTH).is_none()
        && match tag.name() {
            "dict" => {
                let mut names = BTreeSet::new();
                // The system reads a number alone under this key as another
                // type of value, and no longer as a dictionary.
                let special = matches!(inside[..], [a, b] if a.text() == Some("CF$UID")
                    && matches!(b.tag_name().name(), "integer" | "real"));
                !special
                    && spaced(node)
                    && inside.chunks(2).all(|pair| {
                        matches!(pair, [a, b] if key(a) && !key(b) && names.insert(a.text()))
                    })
            }
            "array" => spaced(node) && !inside.iter().any(key),
            "true" | "false" => !node.has_children(),
            "key" | "string" => text.is_some() || !node.has_children(),
            // ponytail: decimal only. The system also takes 0x numbers, and
            // names such as nan for a real.
            "integer" => {
                number.is_some_and(|n| n.parse::<i64>().is_ok() || n.parse::<u64>().is_ok())
            }
            "real" => number.is_some_and(|n| {
                let digits = |b| matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E');
                n.bytes().all(digits) && n.parse().is_ok_and(f64::is_finite)
            }),
            "date" => bare.is_some_and(|date| {
                // The parser alone also takes spaces and single digits.
                let form = b"0000-00-00T00:00:00Z";
                let same = |(a, b): (u8, &u8)| a == *b || *b == b'0' && a.is_ascii_digit();
                // It takes a second 60 for a leap second in any minute.
                date.len() == form.len()
                    && !date.ends_with(":60Z")
                    && date.bytes().zip(form).all(same)
                    && chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%dT%H:%M:%SZ").is_ok()
            }),
            // Whole groups of four and at least one. The system drops the rest.
            "data" => bare.is_some_and(|data| {
                let code = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/');
                let written: Vec<u8> = data.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
                let end = written.iter().take_while(|b| code(b)).count();
                let rest = &written[end..];
                end > 0
                    && written.len().is_multiple_of(4)
                    && matches!(rest, [] | [b'='] | [b'=', b'='])
            }),
            _ => false,
        }
}

/// Whether only white space stands between the elements of this one.
fn spaced(node: Node) -> bool {
    let mut texts = node.children().filter(Node::is_text).map(source);
    texts.all(|text| text.bytes().all(|byte| byte.is_ascii_whitespace()))
}

/// The start of an element without its marks. The system ends it at the first
/// `>`, also inside an attribute, so a value may not have one.
fn opening<'a>(node: Node<'a, '_>) -> &'a str {
    let start = source(node).split('>').next().unwrap_or_default();
    let start = start.trim_start_matches('<');
    start.strip_suffix('/').unwrap_or(start).trim_ascii_end()
}

/// What the file has for this node, before anything is decoded.
fn source<'a>(node: Node<'a, '_>) -> &'a str {
    &node.document().input_text()[node.range()]
}

fn elements<'a, 'i>(node: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    node.children().filter(Node::is_element).collect()
}

/// The text of an element that holds nothing else.
fn plain<'a>(node: Node<'a, '_>, tag: &str) -> Option<&'a str> {
    let mut inside = node.children();
    let text = inside.next()?;
    (node.has_tag_name(tag) && text.is_text() && inside.next().is_none())
        .then(|| text.text())
        .flatten()
}

/// The old relay's process that this manager started with sending off.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Instance {
    pid: i32,
    start: u64,
}

/// Moves two bound services and nothing else. It sends no signal, and takes a
/// fact that it cannot read as an error.
pub struct BoundManager<M> {
    pub(super) root: Root,
    binding: Binding,
    pub(super) machine: M,
    changed: Cell<bool>,
    /// The end of the wait that each role's removal began, until `stop` takes it.
    leaving: [Cell<Option<Duration>>; 2],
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
            changed: Cell::new(false),
            leaving: Default::default(),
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

    /// Whether a call that can change a service was made, whatever came of it.
    pub fn changed(&self) -> bool {
        self.changed.get()
    }

    fn act(&self, action: &str, role: Role, limit: Duration) -> Result<i32> {
        if action != "print" {
            self.changed.set(true);
        }
        let args = self.args(action, role);
        let args: Vec<_> = args.iter().map(|arg| arg.as_os_str()).collect();
        self.machine.tool(&args, limit)
    }

    fn done(&self, action: &str, role: Role) -> Result<()> {
        match self.act(action, role, LIMIT)? {
            0 => Ok(()),
            _ => Err(Error::Service),
        }
    }

    /// Look until the change shows. `None` once the time is used up, also by
    /// a look that saw the change too late.
    pub(super) fn wait<T>(
        &self,
        look: impl Fn(Duration) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.wait_until(self.machine.now() + WAIT, look)
    }

    fn wait_until<T>(
        &self,
        end: Duration,
        look: impl Fn(Duration) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        loop {
            let left = end.saturating_sub(self.machine.now());
            if left.is_zero() {
                return Ok(None);
            }
            if let Some(found) = look(left.min(LIMIT))? {
                return Ok((self.machine.now() <= end).then_some(found));
            }
            self.machine.pause();
        }
    }

    pub(super) fn loaded(&self, role: Role, limit: Duration) -> Result<bool> {
        match self.act("print", role, limit)? {
            0 => Ok(true),
            UNKNOWN => Ok(false),
            _ => Err(Error::Service),
        }
    }

    /// The running copies of a bound executable.
    pub(super) fn copies(processes: &[Process], file: &Path) -> Result<Vec<Instance>> {
        let name = file.file_name().unwrap_or_default().as_encoded_bytes();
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

    /// The names and paths, without the digests. A file that was replaced and
    /// verified again is still the same service.
    fn identity(&self) -> String {
        let both = [&self.binding.legacy, &self.binding.achan];
        let names = both.map(|b| (&b.service, b.files().map(|(path, _)| path)));
        sha(format!("{names:?}").as_bytes())
    }

    fn status(&self, role: Role) -> Result<Status> {
        let loaded = self.loaded(role, LIMIT)?;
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
        Ok(Status {
            loaded,
            running,
            driver_active: !drivers.is_empty(),
            sending,
            always_respawns: running && !loaded,
            trusted: trusted(self.binding.role(role))?,
        })
    }

    /// Only asks for it. The tool can remove a service and still report a
    /// failure, so the exit code of the removal says nothing. `stop` looks
    /// whether the service and its processes are gone.
    fn unload(&mut self, role: Role) -> Result<()> {
        self.leaving[role as usize].set(None);
        // A service that stays enabled comes back with the next login.
        let disabled = self.done("disable", role);
        if self.loaded(role, LIMIT)? {
            // The time of the removal itself is part of the wait.
            self.leaving[role as usize].set(Some(self.machine.now() + WAIT));
            self.act("bootout", role, LIMIT)?;
        }
        disabled
    }

    /// One wait for the service to be gone and its processes to end. What
    /// happens after it is too late: the change stops here.
    fn stop(&mut self, role: Role) -> Result<()> {
        let end = self.leaving[role as usize].take();
        let end = end.unwrap_or_else(|| self.machine.now() + WAIT);
        self.wait_until(end, |limit| {
            if self.loaded(role, limit)? {
                return Ok(None);
            }
            let [programs, drivers] = self.running(role)?;
            Ok((programs.is_empty() && drivers.is_empty()).then_some(()))
        })?
        .ok_or(Error::Incumbent)?;
        if role == Role::Legacy {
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
        if !self.loaded(role, LIMIT)? {
            return Err(Error::Service);
        }
        let programs = self
            .wait(|_| {
                let [programs, _] = self.running(role)?;
                Ok((!programs.is_empty()).then_some(programs))
            })?
            .ok_or(Error::StartTimeout)?;
        if role == Role::Legacy && !sending {
            self.root.store(RUNNING, &programs.first())?;
        }
        Ok(())
    }
}
