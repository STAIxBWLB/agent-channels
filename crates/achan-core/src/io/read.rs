//! Recorded provider reads. One workspace writer owns the complete call,
//! including the subprocess. A runner receives a named plan and bytes only.
mod chat;
mod policy;
mod records;
mod store;
#[cfg(test)]
mod tests;

use super::{Provider, compare, transport};
use crate::{Workspace, workspace::check_path};
use chrono::{DateTime, Days, SecondsFormat};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub use store::stage;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    Invalid,
    Unsafe,
    MissingConfig,
    Disabled,
    NotDeclared,
    MissingGrant,
    MissingScope,
    Unverified,
    ResourceDenied,
    SessionExpired,
    Unsupported,
    Delegated,
    Excluded,
    Storage,
    Incomplete,
    Timeout,
    OutputLimit,
    Runner,
    Stale,
    Conflict,
    Digest,
    #[serde(rename = "digest")]
    DownloadDigest,
    Mismatch,
    Unbound,
    UnsupportedRuntime,
    ProgramDigest,
    BindingChanged,
    #[serde(rename = "invalid")]
    InvalidBinding,
}

impl From<transport::Refusal> for Error {
    fn from(reason: transport::Refusal) -> Self {
        use transport::Refusal;
        match reason {
            Refusal::Invalid => Self::InvalidBinding,
            Refusal::Unsafe => Self::Unsafe,
            Refusal::Unbound => Self::Unbound,
            Refusal::Runtime => Self::UnsupportedRuntime,
            Refusal::Digest => Self::ProgramDigest,
        }
    }
}

impl From<compare::Failure> for Error {
    fn from(reason: compare::Failure) -> Self {
        match reason {
            compare::Failure::Isolation => Self::Unsafe,
            compare::Failure::Storage => Self::Storage,
            // compare::read uses InvalidPage only for oversized files.
            compare::Failure::InvalidPage => Self::OutputLimit,
            _ => Self::Invalid,
        }
    }
}

fn load_json<T: DeserializeOwned>(file: &Path) -> Result<T> {
    serde_json::from_slice(&compare::read(file)?).map_err(|_| Error::Invalid)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Source {
    key: String,
    provider: String,
    account: String,
    channel: String,
    operation: String,
    resource: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: String,
    team: Option<String>,
    #[serde(default)]
    members: BTreeMap<String, String>,
    priority: Option<String>,
    #[serde(default)]
    contexts: Vec<String>,
}

fn segment(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn resource(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_@.:+".contains(&b))
}

impl Source {
    fn chat(&self) -> bool {
        matches!(
            self.operation.as_str(),
            "message.scan"
                | "session.read"
                | "export.import"
                | "teams.chat.read"
                | "teams.channel.read"
        )
    }
    fn scope(&self) -> String {
        compare::digest((
            "achan-read/v1",
            &self.provider,
            &self.account,
            &self.operation,
            &self.team,
            &self.resource,
            &self.channel,
        ))
    }
    fn validate(&self) -> Result<()> {
        if !segment(&self.key)
            || !segment(&self.channel)
            || !resource(&self.account)
            || !resource(&self.resource)
            || self.team.as_deref().is_some_and(|t| !resource(t))
            || (!self.slug.is_empty() && !segment(&self.slug))
        {
            return Err(Error::Unsafe);
        }
        let provider = Provider::parse(&self.provider).ok_or(Error::Unsupported)?;
        if provider == Provider::Kakao
            || provider
                .resolve(&self.operation)
                .is_none_or(|op| op.name != self.operation)
        {
            return Err(Error::Unsupported);
        }
        if provider == Provider::Telegram
            && self
                .resource
                .parse::<i64>()
                .ok()
                .is_none_or(|v| v == 0 || v.to_string() != self.resource)
        {
            return Err(Error::Invalid);
        }
        if self.chat() {
            chat::validate(self)?;
        }
        Ok(())
    }
}

/// No public constructor: only a checked, local request can reach a runner.
pub struct ReadPlan<'a> {
    source: &'a Source,
    token: &'a str,
    input: &'a [u8],
    since: &'a str,
    until: &'a str,
}
impl ReadPlan<'_> {
    pub fn provider(&self) -> &str {
        &self.source.provider
    }
    pub fn operation(&self) -> &str {
        &self.source.operation
    }
    pub fn source(&self) -> &str {
        &self.source.key
    }
    pub fn token(&self) -> &str {
        self.token
    }
    pub fn input(&self) -> &[u8] {
        self.input
    }
    pub fn account(&self) -> &str {
        &self.source.account
    }
    /// The complete typed request for a bound executable. Accounts, resources
    /// and page tokens travel on stdin only.
    pub fn request(&self) -> Vec<u8> {
        let request = json!({
            "schema": transport::PROTOCOL, "provider": self.source.provider,
            "account": self.source.account, "operation": self.source.operation,
            "resource": self.source.resource, "team": self.source.team,
            "token": self.token, "since": self.since, "until": self.until,
        });
        format!("{request}\n").into_bytes()
    }
}
pub trait Runner {
    /// Whether each page comes from the recording in this copy.
    fn recorded(&self) -> bool {
        true
    }
    /// Refuse an unusable transport before any launch. Repeated for each page.
    fn ready(&self, _: &ReadPlan<'_>) -> Result<()> {
        Ok(())
    }
    fn run(&self, plan: &ReadPlan<'_>) -> Result<Vec<u8>>;
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Recording {
    schema: String,
    now: String,
    window_days: u32,
    sources: Vec<Source>,
}

struct Session {
    root: PathBuf,
    ws: Workspace,
    recording: Recording,
    start: String,
}

impl Session {
    fn plan<'a>(&'a self, source: &'a Source, token: &'a str, input: &'a [u8]) -> ReadPlan<'a> {
        ReadPlan {
            source,
            token,
            input,
            since: &self.start,
            until: &self.recording.now,
        }
    }

    fn open(root: &Path) -> Result<Self> {
        if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(Error::Unsafe);
        }
        let root = root.canonicalize().map_err(|_| Error::Unsafe)?;
        if compare::read(&root.join(".achan-read")).map_err(|_| Error::Unsafe)?
            != b"achan-read/v1\n"
        {
            return Err(Error::Unsafe);
        }
        let recording: Recording = load_json(&root.join("read.json"))?;
        let now = DateTime::parse_from_rfc3339(&recording.now).map_err(|_| Error::Invalid)?;
        if recording.schema != "achan-read/v1"
            || now.offset().local_minus_utc() != 9 * 3600
            || now.to_rfc3339_opts(SecondsFormat::Secs, false) != recording.now
            || !(1..=366).contains(&recording.window_days)
            || !(1..=64).contains(&recording.sources.len())
        {
            return Err(Error::Invalid);
        }
        let start = now
            .checked_sub_days(Days::new(recording.window_days.into()))
            .ok_or(Error::Invalid)?
            .to_rfc3339_opts(SecondsFormat::Secs, false);
        let (mut names, mut scopes) = (BTreeSet::new(), BTreeSet::new());
        for s in &recording.sources {
            if !names.insert(&s.key) || !scopes.insert(s.scope()) {
                return Err(Error::Conflict);
            }
        }
        // Check the registry's size and file constraints before the generic
        // workspace loader opens the same local configuration.
        let config = root.join("workspace.config.yaml");
        check_path(&config).map_err(|_| Error::Unsafe)?;
        let meta = config
            .symlink_metadata()
            .map_err(|_| Error::MissingConfig)?;
        if !meta.is_file() {
            return Err(Error::Unsafe);
        }
        if meta.len() > super::config::LIMIT {
            return Err(Error::OutputLimit);
        }
        let ws = Workspace::load(&root).map_err(|_| Error::MissingConfig)?;
        if ws.root != root.join("inbox")
            || ws.state != ws.root.join("_state")
            || ws.receipts != ws.state.join("index.jsonl")
            || !ws.collection_paths_available(&ws.state.join("reads"), &ws.root.join("auto"))
        {
            return Err(Error::Unsafe);
        }
        for path in [ws.state.join("reads"), ws.root.join("auto")] {
            check_path(&path).map_err(|_| Error::Unsafe)?;
        }
        Ok(Self {
            root,
            ws,
            recording,
            start,
        })
    }

    fn authorize(&self, s: &Source, managed: bool) -> Result<()> {
        s.validate()?;
        if self
            .ws
            .channels
            .get(&s.channel)
            .is_none_or(|c| c.provider != s.provider)
        {
            return Err(Error::MissingConfig);
        }
        policy::authorize(&self.root, s, managed)
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub ok: bool,
    pub launches: usize,
    sources: Vec<SourceResult>,
    pairs: Vec<[String; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'static str>,
}

#[derive(Debug, Default, Serialize)]
struct SourceResult {
    source: String,
    count: usize,
    added: usize,
    handles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Error>,
    /// Why receipt history cleanup is still due. The intake is committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    cleanup: Option<Error>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    schema: String,
    provider: String,
    operation: String,
    account: String,
    resource: String,
    token: String,
    next: Option<String>,
    complete: bool,
    rows: Vec<Value>,
    helper: Option<String>,
    history: Option<bool>,
    media: Option<bool>,
    #[serde(default)]
    preview: bool,
}

// Never commit a prefix. A failed page, a repeated token or a bounded
// preview holds the entire source, independently of other sources.
fn fetch(
    session: &Session,
    source: &Source,
    runner: &impl Runner,
    managed: bool,
    launches: &mut usize,
) -> Result<Vec<Value>> {
    let mut seen = BTreeSet::new();
    let mut remaining = compare::LIMIT as usize;
    let mut token = "0".to_owned();
    let mut rows = Vec::new();
    loop {
        if !segment(&token) || seen.len() >= 16 || !seen.insert(token.clone()) {
            return Err(Error::Incomplete);
        }
        let input = if runner.recorded() {
            let path = session
                .root
                .join("pages")
                .join(&source.key)
                .join(format!("{token}.json"));
            check_path(&path).map_err(|_| Error::Unsafe)?;
            if !path.try_exists().map_err(|_| Error::Storage)? {
                return Err(Error::Incomplete);
            }
            compare::read(&path)?
        } else {
            Vec::new()
        };
        if input.len() > 1024 * 1024 {
            return Err(Error::OutputLimit);
        }
        // A grant can be revoked between recorded pages.
        session.authorize(source, managed)?;
        let plan = session.plan(source, &token, &input);
        runner.ready(&plan)?;
        *launches += 1;
        let bytes = runner.run(&plan)?;
        if bytes.len() > 1024 * 1024 {
            return Err(Error::OutputLimit);
        }
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or(Error::OutputLimit)?;
        if bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(Error::Invalid);
        }
        let page: Page = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
        if page.schema != "achan-read-page/v1"
            || page.token != token
            || page.provider != source.provider
            || page.operation != source.operation
            || page.account != source.account
            || page.resource != source.resource
        {
            return Err(Error::Invalid);
        }
        if page.preview
            || (source.provider == "telegram"
                && (page.helper.as_deref() != Some("telegram-helper/v1")
                    || page.history != Some(true)
                    || page.media != Some(true)))
        {
            return Err(Error::Incomplete);
        }
        if rows.len() + page.rows.len() > 4096 {
            return Err(Error::OutputLimit);
        }
        rows.extend(page.rows);
        match page.next {
            Some(next) => token = next,
            None if page.complete => return Ok(rows),
            None => return Err(Error::Incomplete),
        }
    }
}

#[derive(Clone, Copy)]
enum Mode<'a> {
    Manual(&'a str, &'a str, &'a str),
    Managed(&'a str),
    Compare(&'a str),
}

impl Mode<'_> {
    fn selects(self, s: &Source) -> bool {
        match self {
            Self::Managed(channel) => channel == "all" || s.channel == channel,
            Self::Manual(_, _, key) | Self::Compare(key) => key == s.key,
        }
    }
    fn check(self, session: &Session, s: &Source) -> Result<()> {
        if let Self::Manual(provider, op, _) = self {
            let operation = Provider::parse(provider)
                .and_then(|p| p.resolve(op))
                .ok_or(Error::Unsupported)?;
            if operation.route == super::Route::Delegated {
                return Err(Error::Delegated);
            }
            if provider != s.provider || operation.name != s.operation {
                return Err(Error::Invalid);
            }
        }
        session.authorize(s, matches!(self, Self::Managed(_)))
    }
}

pub fn read(
    root: &Path,
    provider: &str,
    operation: &str,
    source: &str,
    runner: &impl Runner,
) -> Result<Report> {
    execute(root, Mode::Manual(provider, operation, source), runner)
}
pub fn collect(root: &Path, channel: &str, runner: &impl Runner) -> Result<Report> {
    execute(root, Mode::Managed(channel), runner)
}
pub fn compare_source(root: &Path, source: &str, runner: &impl Runner) -> Result<Report> {
    execute(root, Mode::Compare(source), runner)
}

fn execute(root: &Path, mode: Mode<'_>, runner: &impl Runner) -> Result<Report> {
    execute_checked(root, mode, runner, |_| Ok(()))
}

// No process or write for an unauthorized source. The preflight can only
// deny. Reopen every input under the single writer lock before dispatch.
fn execute_checked(
    root: &Path,
    mode: Mode<'_>,
    runner: &impl Runner,
    step: impl Fn(&str) -> Result<()>,
) -> Result<Report> {
    let before = Session::open(root)?;
    let selected: Vec<_> = before
        .recording
        .sources
        .iter()
        .filter(|s| mode.selects(s))
        .collect();
    if selected.is_empty() {
        return Err(Error::Invalid);
    }
    let decisions: Vec<_> = selected
        .iter()
        .map(|s| {
            mode.check(&before, s)?;
            runner.ready(&before.plan(s, "0", &[]))
        })
        .collect();
    let any = decisions.iter().any(Result::is_ok);
    // Conservative cutoff even when acquisition waits for another writer.
    let locked_at = std::time::SystemTime::now();
    let _lock = if any && !matches!(mode, Mode::Compare(_)) {
        Some(before.ws.lock().map_err(|_| Error::Storage)?)
    } else {
        None
    };
    let session = Session::open(root)?;
    if session.recording != before.recording || session.root != before.root {
        return Err(Error::Conflict);
    }
    let mut report = Report {
        ok: true,
        ..Report::default()
    };
    let mut mail = Vec::new();
    let mut mail_handles = Vec::new();
    for (source, preflight) in selected.into_iter().zip(decisions) {
        let outcome = preflight.and_then(|()| {
            mode.check(&session, source)?;
            let managed = matches!(mode, Mode::Managed(_));
            let rows = fetch(&session, source, runner, managed, &mut report.launches)?;
            let batch =
                store::Batch::new(&session, source, rows, !matches!(mode, Mode::Compare(_)))?;
            mode.check(&session, source)?;
            // A binding withdrawn during the read also withdraws its result.
            runner.ready(&session.plan(source, "0", &[]))?;
            let result = match mode {
                Mode::Compare(_) => batch.check(&session, source)?,
                _ => batch.publish(&session, source, managed, locked_at, &step)?,
            };
            for (item, handle) in batch.envelopes.iter().zip(&result.handles) {
                if item["schema"] == "mail-msg/v1" {
                    mail.push(item.clone());
                    mail_handles.push(handle.clone());
                }
            }
            Ok(result)
        });
        report.sources.push(outcome.unwrap_or_else(|error| {
            report.ok = false;
            report.error.get_or_insert(error);
            SourceResult {
                source: source.scope(),
                error: Some(error),
                ..SourceResult::default()
            }
        }));
    }
    // A partial pass must not turn a potential third copy into a unique pair.
    if report.ok {
        report.pairs = records::pairs(&mail)
            .into_iter()
            .map(|(a, b)| [mail_handles[a].clone(), mail_handles[b].clone()])
            .collect();
    }
    Ok(report)
}
