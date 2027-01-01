use crate::{Error, Ledger, Log, Manifest, Result, request::RequestPolicy};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Deserialize)]
struct Config {
    inbox: Inbox,
}

#[derive(Deserialize)]
struct Inbox {
    root: PathBuf,
    owner_requests: Option<RequestPolicy>,
    schema_version: Option<u32>,
    // Any YAML value, so that a wrong one turns filing off and nothing else.
    filing: Option<serde_norway::Value>,
    #[serde(default)]
    paths: Paths,
    #[serde(default)]
    naming: Naming,
    channels: HashMap<String, Channel>,
}

#[derive(Default, Deserialize)]
struct Paths {
    items: Option<PathBuf>,
    pending: Option<PathBuf>,
    done: Option<PathBuf>,
    failed: Option<PathBuf>,
    duplicate: Option<PathBuf>,
    rejected: Option<PathBuf>,
    state: Option<PathBuf>,
    receipts: Option<PathBuf>,
    cursors: Option<PathBuf>,
    claims: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct Naming {
    manifest_file: Option<String>,
    summary_file: Option<String>,
    route_file: Option<String>,
    raw_dir: Option<String>,
    item_id_template: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Channel {
    pub provider: String,
    pub kind: String,
    #[serde(default)]
    pub source_kinds: HashMap<String, String>,
    #[serde(default)]
    pub drop_paths: Vec<PathBuf>,
    #[serde(default)]
    pub drop_ignore: Vec<String>,
}

pub struct Workspace {
    receipt_prefix: String,
    pub(crate) base: PathBuf,
    pub(crate) config_digest: String,
    pub(crate) summary: String,
    pub(crate) route: String,
    pub(crate) owner_requests: Option<RequestPolicy>,
    pub(crate) root: PathBuf,
    pub(crate) items: PathBuf,
    pub(crate) pending: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) receipts: PathBuf,
    pub(crate) cursors: PathBuf,
    pub(crate) claims: PathBuf,
    pub(crate) filing: crate::item::Switch,
    pub(crate) terminal: [PathBuf; 4],
    pub(crate) manifest: String,
    pub(crate) raw: String,
    pub(crate) template: String,
    pub(crate) channels: HashMap<String, Channel>,
}

#[derive(Default, Serialize)]
pub struct Report {
    pub pending: usize,
    pub receipts: usize,
    pub cursors: usize,
}

/// Why a pending entry is not accepted. An entry counts once, under the
/// first cause that applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum PendingHold {
    Linked,
    NameCollision,
    MissingManifest,
    InvalidManifest,
    IdMismatch,
    MissingReceipt,
}

impl From<PendingHold> for Error {
    fn from(hold: PendingHold) -> Self {
        match hold {
            PendingHold::MissingManifest => Self::MissingManifest,
            PendingHold::MissingReceipt => Self::MissingReceipt,
            _ => Self::Manifest,
        }
    }
}

/// Counts only. No ID, directory name or path of a held entry.
#[derive(Default, Serialize)]
pub struct PendingDiagnostics {
    total: usize,
    accepted: usize,
    pub held: usize,
    reasons: BTreeMap<PendingHold, usize>,
}

const LINKED: &str = "replace the symbolic link with the original item";

pub(crate) fn single(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

pub(crate) fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

// Compare ownership conservatively across normalizing filesystems. Only
// the comparison uses normalized text. Keep the actual path for file I/O.
pub(crate) fn overlaps(left: &Path, right: &Path) -> bool {
    left.components().zip(right.components()).all(|(a, b)| {
        let (a, b) = (a.as_os_str(), b.as_os_str());
        if a.eq_ignore_ascii_case(b) {
            return true;
        }
        match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) if !a.is_ascii() || !b.is_ascii() => a
                .nfc()
                .flat_map(char::to_lowercase)
                .eq(b.nfc().flat_map(char::to_lowercase)),
            _ => false,
        }
    })
}

// The ID is used as a path below pending. A name in another Unicode form is
// the same item only when that path opens the same directory.
fn names_item(name: &str, id: &str, same_dir: impl FnOnce() -> bool) -> bool {
    name == id || (name.nfc().eq(id.nfc()) && same_dir())
}

pub(crate) fn item_id_matches(dir: &Path, id: &str) -> bool {
    dir.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| names_item(name, id, || same_dir(dir, &dir.with_file_name(id))))
}

pub(crate) fn terminal_name_matches(name: &str, id: &str, maru: bool) -> bool {
    let suffix = name.strip_prefix(id).or_else(|| {
        if !maru {
            return None;
        }
        // Maru treats the part after the last dot as a file extension.
        let (stem, ext) = id.rsplit_once('.')?;
        let (copy, copy_ext) = name.rsplit_once('.')?;
        if stem.is_empty() || ext != copy_ext {
            return None;
        }
        copy.strip_prefix(stem)
    });
    matches!(suffix, Some("" | "-copy"))
        || suffix
            .and_then(|s| s.strip_prefix("-copy-"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// Normalized names that more than one directory carries.
fn collisions<'a>(names: impl Iterator<Item = &'a str>) -> HashSet<String> {
    let mut seen = HashSet::new();
    names
        .map(|name| name.nfc().collect::<String>())
        .filter(|name| !seen.insert(name.clone()))
        .collect()
}

#[cfg(unix)]
fn same_dir(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(left), Ok(right)) = (left.symlink_metadata(), right.symlink_metadata()) else {
        return false;
    };
    left.is_dir() && (left.dev(), left.ino()) == (right.dev(), right.ino())
}

// ponytail: only an exact name is accepted here, because std has no stable
// file identity on this platform. Compare file IDs if intake runs on it.
#[cfg(not(unix))]
fn same_dir(_: &Path, _: &Path) -> bool {
    false
}

fn intake_ids(receipts: &Ledger) -> HashSet<&str> {
    receipts
        .rows()
        .iter()
        .filter(|r| matches!(r["event"].as_str(), Some("ingest" | "intake")))
        .filter_map(|r| r["item_id"].as_str())
        .collect()
}

// Reject links in output paths, including a dangling link at the leaf.
pub(crate) fn check_path(path: &Path) -> Result<()> {
    for part in path.ancestors() {
        match part.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return Err(Error::Config),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn log(path: &Path, kind: Log) -> Result<Ledger> {
    match fs::read(path) {
        Ok(bytes) => Ledger::parse(&bytes, kind),
        Err(e) if e.kind() == ErrorKind::NotFound => Ledger::parse(&[], kind),
        Err(e) => Err(e.into()),
    }
}

impl Workspace {
    /// Load just the discovery sections without opening the inbox or provider state.
    pub fn io_registry(root: &Path) -> Result<crate::io::Registry> {
        crate::io::Registry::load(root)
    }

    /// Load for a read-only command, which never follows a linked configuration.
    pub fn load_unlinked(root: &Path) -> Result<Self> {
        if !root
            .join("workspace.config.yaml")
            .symlink_metadata()
            .map_err(Error::workspace_access)?
            .is_file()
        {
            return Err(Error::Config);
        }
        Self::load(root)
    }

    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize().map_err(Error::workspace_access)?;
        let bytes =
            fs::read(root.join("workspace.config.yaml")).map_err(Error::workspace_access)?;
        let Config { inbox } = serde_norway::from_slice(&bytes).map_err(|_| Error::Config)?;
        let dir = if let Ok(tail) = inbox.root.strip_prefix("~") {
            std::env::home_dir().ok_or(Error::Config)?.join(tail)
        } else {
            root.join(&inbox.root)
        };
        // A copied config must not redirect the writer to another workspace.
        let inbox_root = dir.strip_prefix(&root).map_err(|_| Error::Config)?;
        if inbox.schema_version.is_some_and(|v| v != 1)
            || !relative(inbox_root)
            || inbox.channels.is_empty()
        {
            return Err(Error::Config);
        }

        let items = inbox.paths.items.unwrap_or_else(|| "items".into());
        let state = inbox.paths.state.unwrap_or_else(|| "_state".into());
        let pending = inbox
            .paths
            .pending
            .unwrap_or_else(|| "items/pending".into());
        let terminal = [
            inbox.paths.done.unwrap_or_else(|| "items/done".into()),
            inbox.paths.failed.unwrap_or_else(|| "items/failed".into()),
            inbox
                .paths
                .duplicate
                .unwrap_or_else(|| "items/duplicate".into()),
            inbox
                .paths
                .rejected
                .unwrap_or_else(|| "items/rejected".into()),
        ];
        let receipts = inbox
            .paths
            .receipts
            .unwrap_or_else(|| state.join("index.jsonl"));
        // Checked when an item is filed, so a wrong path holds filing only.
        let claims = inbox
            .paths
            .claims
            .unwrap_or_else(|| receipts.with_file_name("route-claims"));
        let cursors = inbox
            .paths
            .cursors
            .unwrap_or_else(|| state.join("sync-cursors.jsonl"));
        if let Some(policy) = &inbox.owner_requests {
            // Unicode case folding and normalization differ across filesystems.
            // Check these configured paths only, never the workspace's own name.
            for (field, path) in [
                ("root", inbox_root),
                ("paths.state", &state),
                ("paths.pending", &pending),
                ("paths.done", &terminal[0]),
                ("paths.failed", &terminal[1]),
                ("paths.duplicate", &terminal[2]),
                ("paths.rejected", &terminal[3]),
                ("paths.receipts", &receipts),
                ("paths.cursors", &cursors),
                ("owner_requests.allowed_signers", &policy.allowed_signers),
            ] {
                if !path.as_os_str().is_ascii() {
                    return Err(Error::NonAsciiPath(field));
                }
            }
        }
        for path in &terminal {
            if !relative(path)
                || path.starts_with(&pending)
                || pending.starts_with(path)
                || path.starts_with(&state)
                || state.starts_with(path)
            {
                return Err(Error::Config);
            }
            check_path(&dir.join(path))?;
        }
        let manifest = inbox
            .naming
            .manifest_file
            .unwrap_or_else(|| "manifest.yaml".into());
        let summary = inbox
            .naming
            .summary_file
            .unwrap_or_else(|| "summary.md".into());
        let route = inbox.naming.route_file.unwrap_or_else(|| "route.md".into());
        let raw = inbox.naming.raw_dir.unwrap_or_else(|| "raw".into());
        let template = inbox
            .naming
            .item_id_template
            .unwrap_or_else(|| "{date}-{channel}-{slug}".into());
        if [&state, &pending, &receipts, &cursors]
            .iter()
            .any(|p| !relative(p))
            || receipts.starts_with(&cursors)
            || cursors.starts_with(&receipts)
            || [&receipts, &cursors]
                .iter()
                .any(|p| p.starts_with(&pending) || pending.starts_with(p) || state.starts_with(p))
            || receipts == state.join("achan.lock")
            || cursors == state.join("achan.lock")
            || pending.starts_with(&state)
            || state.starts_with(&pending)
            || !single(&manifest)
            || !single(&raw)
            || !single(&summary)
            || !single(&route)
            || [&manifest, &raw, &summary, &route]
                .map(|name| name.to_lowercase().nfc().collect::<String>())
                .into_iter()
                .collect::<HashSet<_>>()
                .len()
                != 4
            || !single(&template)
        {
            return Err(Error::Config);
        }
        for file in [&pending, &state, &receipts, &cursors] {
            check_path(&dir.join(file))?;
        }
        let mut owner_requests = inbox.owner_requests;
        if let Some(policy) = &mut owner_requests {
            let requests = Path::new("requests");
            let ledger = state.join(crate::request::LEDGER);
            if !relative(&policy.allowed_signers)
                || overlaps(&root.join(&policy.allowed_signers), &dir)
                || [&pending, &state, &receipts, &cursors]
                    .into_iter()
                    .chain(&terminal)
                    .any(|p| overlaps(p, requests))
                || overlaps(&ledger, &receipts)
                || overlaps(&ledger, &cursors)
            {
                return Err(Error::Config);
            }
            for (name, channel) in &inbox.channels {
                for (index, path) in channel.drop_paths.iter().enumerate() {
                    let rule = if !path.as_os_str().is_ascii() {
                        "use only ASCII characters in the drop path"
                    } else if !relative(path) {
                        "use a relative path under the inbox root without parent traversal"
                    } else if overlaps(path, requests) {
                        "keep the drop separate from requests/"
                    } else if overlaps(path, &state) {
                        "keep the drop separate from the state directory"
                    } else if overlaps(path, &pending) {
                        "keep the drop separate from the pending queue"
                    } else if terminal.iter().any(|p| overlaps(path, p)) {
                        "keep the drop separate from terminal directories"
                    } else {
                        match check_path(&dir.join(path)) {
                            Ok(()) => continue,
                            Err(Error::Config) => "use a path without symlinked components",
                            Err(Error::Io) => {
                                return Err(Error::DropPathIo {
                                    channel: name.clone(),
                                    index,
                                });
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    return Err(Error::DropPath {
                        channel: name.clone(),
                        index,
                        rule,
                    });
                }
            }
            policy.allowed_signers = root.join(&policy.allowed_signers);
        }
        let pending = dir.join(pending);
        // A literal backslash on Unix is not a Windows separator. Reject
        // unrepresentable configured components before any publication.
        let receipt_prefix = pending
            .strip_prefix(&root)
            .map_err(|_| Error::Config)?
            .iter()
            .map(|part| part.to_str().filter(|s| single(s)).ok_or(Error::Config))
            .collect::<Result<Vec<_>>>()?
            .join("/");
        Ok(Self {
            config_digest: format!("{:x}", Sha256::digest(&bytes)),
            base: root,
            summary,
            route,
            owner_requests,
            items,
            pending,
            terminal: terminal.map(|p| dir.join(p)),
            state: dir.join(state),
            receipts: dir.join(receipts),
            cursors: dir.join(cursors),
            claims,
            filing: crate::item::Switch::parse(inbox.filing.as_ref()),
            receipt_prefix,
            root: dir,
            manifest,
            raw,
            template,
            channels: inbox.channels,
        })
    }

    /// Keep private collection output away from configured inbox consumers.
    /// Compare whole path components, including on case-insensitive volumes.
    pub(crate) fn collection_paths_available(&self, checkpoint: &Path, index_dir: &Path) -> bool {
        let clashes = |path: &Path| overlaps(path, checkpoint) || overlaps(path, index_dir);
        !clashes(&self.cursors)
            && !clashes(&self.pending)
            && !self.terminal.iter().any(|dir| clashes(dir))
            && self
                .channels
                .values()
                .flat_map(|channel| &channel.drop_paths)
                .all(|dir| {
                    !dir.components().any(|c| c == Component::ParentDir)
                        && !clashes(&self.root.join(dir))
                })
    }

    pub(crate) fn receipt_dest(&self, id: &str) -> Result<String> {
        if !single(id) {
            return Err(Error::Manifest);
        }
        Ok(format!("{}/{id}", self.receipt_prefix))
    }

    // Terminal directories remain authoritative even when a ledger was lost.
    // Copies can have a different directory name and older, partial manifests.
    pub(crate) fn settled(
        &self,
        id: &str,
        matches: impl Fn(&serde_norway::Value) -> Result<bool>,
    ) -> Result<bool> {
        self.any_terminal(|name, item| {
            let maru = !item.starts_with(&self.root);
            let named = name.is_some_and(|name| terminal_name_matches(name, id, maru));
            // Inside the inbox a directory name alone can prove settlement.
            // Beside it, unrelated directories need not be items at all.
            if named && !maru {
                return Ok(true);
            }
            match self.terminal_doc(item)? {
                Some(doc) => Ok(named || doc["id"].as_str() == Some(id) || matches(&doc)?),
                None => Ok(false),
            }
        })
    }

    /// Read every terminal manifest by the import lookup's rules, without a
    /// lock. A failure here is one that refuses every new import.
    pub fn check_terminal(&self) -> Result<()> {
        self.any_terminal(|_, item| self.terminal_doc(item).map(|_| false))
            .map(drop)
    }

    // Scan and intake share this read-only traversal. Filing and cleanup
    // use only the four configured terminal directories.
    pub(crate) fn any_terminal(
        &self,
        mut visit: impl FnMut(Option<&str>, &Path) -> Result<bool>,
    ) -> Result<bool> {
        let rejected = self.root.with_file_name("rejected");
        // Multiple terminal states may share a folder. Keep lookup order
        // without counting its evidence twice.
        let mut dirs = VecDeque::new();
        for dir in &self.terminal {
            if !dirs.contains(dir) {
                dirs.push_back(dir.clone());
            }
        }
        if rejected != self.root && !same_dir(&rejected, &self.root) {
            dirs.push_back(rejected.clone());
        }
        while let Some(dir) = dirs.pop_front() {
            check_path(&dir).map_err(|error| match error {
                Error::Config => self.blocked(&dir, LINKED),
                other => other,
            })?;
            // Only the optional sibling can be an unrelated regular file.
            if !dir.try_exists()? || (dir == rejected && dir.symlink_metadata()?.is_file()) {
                continue;
            }
            // Sorted, so every command names the same item first.
            let mut entries = fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let ty = entry.file_type()?;
                if ty.is_symlink() {
                    return Err(self.blocked(&entry.path(), LINKED));
                }
                if !ty.is_dir() {
                    continue;
                }
                let name = entry.file_name();
                // Only a configured channel immediately below the sibling
                // rejected folder opens a second level. Never walk item trees.
                if dir == rejected && name.to_str().is_some_and(|s| self.channels.contains_key(s)) {
                    dirs.push_back(entry.path());
                    continue;
                }
                if visit(name.to_str(), &entry.path())? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn terminal_doc(&self, item: &Path) -> Result<Option<serde_norway::Value>> {
        let file = item.join(&self.manifest);
        check_path(&file).map_err(|error| match error {
            Error::Config => self.blocked(item, LINKED),
            other => other,
        })?;
        match file.metadata() {
            // Opening a pipe would wait for a writer.
            Ok(meta) if !meta.is_file() => {
                return Err(self.blocked(item, "replace its manifest with a regular file"));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            _ => {}
        }
        self.terminal_yaml(item, &fs::read(file)?)
            .map_err(|_| self.blocked(item, "make its manifest one valid YAML document"))
    }

    // Outside the inbox, a readable document may belong to another tool.
    // Parse first so malformed YAML still blocks both scan and import.
    pub(crate) fn terminal_yaml(
        &self,
        item: &Path,
        bytes: &[u8],
    ) -> Result<Option<serde_norway::Value>> {
        let doc: serde_norway::Value =
            serde_norway::from_slice(bytes).map_err(|_| Error::Manifest)?;
        Ok((item.starts_with(&self.root) || doc["schema"] == "inbox-item/v1").then_some(doc))
    }

    fn blocked(&self, item: &Path, rule: &'static str) -> Error {
        let path = match item.strip_prefix(&self.root) {
            Ok(path) => path.to_owned(),
            Err(_) => Path::new("../rejected").join(
                item.strip_prefix(self.root.with_file_name("rejected"))
                    .unwrap_or(Path::new("")),
            ),
        };
        // Escape a name that is not UTF-8. A backslash is doubled everywhere,
        // so an escaped name cannot equal the name of another item.
        let parts: Vec<_> = path
            .iter()
            .map(|part| match part.to_str() {
                Some(name) => name.replace('\\', r"\\"),
                None => part.as_encoded_bytes().escape_ascii().to_string(),
            })
            .collect();
        Error::Terminal {
            path: parts.join("/"),
            rule,
        }
    }

    pub(crate) fn read(&self, diagnostic: bool) -> Result<(Ledger, Ledger, Vec<Manifest>)> {
        let receipts = log(&self.receipts, Log::Receipts)?;
        let cursors = log(&self.cursors, Log::Cursors)?;
        let mut items = Vec::new();
        for entry in self.scan_pending()? {
            match entry {
                Ok(item) => items.push(item),
                // An unrelated orphan cannot match a key. Staging still
                // checks the destination exists before publishing.
                Err(PendingHold::MissingManifest) if !diagnostic => {}
                Err(hold) => return Err(hold.into()),
            }
        }
        Ok((receipts, cursors, items))
    }

    // Judge every entry, so a diagnostic can count the causes. Callers that
    // need the items must stop at the first hold.
    fn scan_pending(&self) -> Result<Vec<std::result::Result<Manifest, PendingHold>>> {
        if !self.pending.try_exists()? {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.pending)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_symlink() || ty.is_dir() {
                entries.push((entry, ty));
            }
        }
        let names: Vec<_> = entries.iter().map(|(entry, _)| entry.file_name()).collect();
        // A link is held on its own and cannot make a directory ambiguous.
        let dirs = entries
            .iter()
            .zip(&names)
            .filter(|((_, ty), _)| ty.is_dir());
        let collisions = collisions(dirs.filter_map(|(_, name)| name.to_str()));
        entries
            .iter()
            .zip(&names)
            .map(|((entry, ty), name)| {
                let name = name.to_str();
                let file = entry.path().join(&self.manifest);
                if ty.is_symlink() || file.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Ok(Err(PendingHold::Linked));
                }
                check_path(&file)?;
                if name.is_some_and(|name| collisions.contains(&name.nfc().collect::<String>())) {
                    return Ok(Err(PendingHold::NameCollision));
                }
                if !file.try_exists()? {
                    return Ok(Err(PendingHold::MissingManifest));
                }
                let Some(item) = fs::read(file)
                    .ok()
                    .and_then(|bytes| Manifest::parse(&bytes).ok())
                else {
                    return Ok(Err(PendingHold::InvalidManifest));
                };
                Ok(if item_id_matches(&entry.path(), item.field("id")) {
                    Ok(item)
                } else {
                    Err(PendingHold::IdMismatch)
                })
            })
            .collect()
    }

    /// Count held pending items by cause, after an inspection failed. The
    /// counts never authorize a write.
    pub fn pending_diagnostics(&self) -> Result<PendingDiagnostics> {
        // Intake publishes the item before its receipt. Read in that order,
        // so a finished import is never counted as a missing receipt.
        let entries = self.scan_pending()?;
        let receipts = log(&self.receipts, Log::Receipts)?;
        let ids = intake_ids(&receipts);
        let mut counts = PendingDiagnostics {
            total: entries.len(),
            ..Default::default()
        };
        for entry in entries {
            let hold = match entry {
                Ok(item) if ids.contains(item.field("id")) => {
                    counts.accepted += 1;
                    continue;
                }
                Ok(_) => PendingHold::MissingReceipt,
                Err(hold) => hold,
            };
            counts.held += 1;
            *counts.reasons.entry(hold).or_default() += 1;
        }
        Ok(counts)
    }

    /// A publish may land between reading the ledger and scanning pending.
    /// Retry a suspected missing receipt once under the existing writer lock.
    /// Opening read-only never creates a directory, a lock file or a ledger.
    pub fn inspect(&self) -> Result<Report> {
        self.inspect_checked(|| {})
    }

    /// Only configured names may leave the workspace. Never use a ledger
    /// value as a new channel label or pass through a raw cursor string.
    pub fn channel_status(&self) -> Result<impl Serialize> {
        #[derive(Serialize)]
        struct ChannelStatus {
            channel: String,
            #[serde(flatten)]
            counts: Report,
            last_run_at: Option<String>,
        }

        let (receipts, cursors, items) = self.checked_records(|| {})?;
        let mut channels: BTreeMap<_, _> = self
            .channels
            .keys()
            .map(|name| (name.as_str(), (Report::default(), None)))
            .collect();
        for item in &items {
            if let Some((counts, _)) = channels.get_mut(item.field("channel")) {
                counts.pending += 1;
            }
        }
        for row in receipts.rows() {
            if let Some((counts, _)) = row["channel"].as_str().and_then(|c| channels.get_mut(c)) {
                counts.receipts += 1;
            }
        }
        for row in cursors.rows() {
            let Some((counts, latest)) = row["channel"].as_str().and_then(|c| channels.get_mut(c))
            else {
                continue;
            };
            counts.cursors += 1;
            if let Some(time) = row["last_run_at"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            {
                *latest = (*latest).max(Some(time.to_utc()));
            }
        }
        Ok(channels
            .into_iter()
            .map(|(name, (counts, latest))| ChannelStatus {
                channel: name.to_owned(),
                counts,
                last_run_at: latest.map(|time| time.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
            })
            .collect::<Vec<_>>())
    }

    /// Read the configured pending queue without exposing manifest contents.
    pub fn pending_ids(&self) -> Result<Vec<String>> {
        let (_, _, items) = self.checked_records(|| {})?;
        let mut ids: Vec<_> = items
            .iter()
            .map(|item| item.field("id").to_owned())
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    pub(crate) fn inspect_checked(&self, before_retry: impl FnOnce()) -> Result<Report> {
        let (receipts, cursors, items) = self.checked_records(before_retry)?;
        Ok(Report {
            pending: items.len(),
            receipts: receipts.rows().len(),
            cursors: cursors.rows().len(),
        })
    }

    pub(crate) fn checked_records(
        &self,
        before_retry: impl FnOnce(),
    ) -> Result<(Ledger, Ledger, Vec<Manifest>)> {
        match self.inspect_once() {
            Err(Error::MissingReceipt) => before_retry(),
            result => return result,
        }
        let path = self.state.join("achan.lock");
        check_path(&path)?;
        let lock = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(Error::MissingReceipt),
            Err(e) => return Err(e.into()),
        };
        lock.lock_shared()?;
        self.inspect_once()
    }

    fn inspect_once(&self) -> Result<(Ledger, Ledger, Vec<Manifest>)> {
        let (receipts, cursors, items) = self.read(true)?;
        let ids = intake_ids(&receipts);
        if items.iter().any(|item| !ids.contains(item.field("id"))) {
            return Err(Error::MissingReceipt);
        }
        Ok((receipts, cursors, items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test file system cannot produce both an alias and a collision.
    // These cases cover the rule itself on every platform.
    #[test]
    fn pending_name_needs_the_same_form_or_the_same_directory() {
        let nfc: String = "합성-항목-é".nfc().collect();
        let nfd: String = nfc.nfd().collect();
        assert_ne!(nfc, nfd);
        for name in ["synthetic-001", &nfc, &nfd] {
            let unused = || panic!("an exact name needs no second check");
            assert!(names_item(name, name, unused));
        }
        for (name, id) in [(&nfd, &nfc), (&nfc, &nfd)] {
            assert!(names_item(name, id, || true));
            assert!(!names_item(name, id, || false));
        }
        // The same directory never excuses a different ID.
        let unused = || panic!("a different ID needs no second check");
        assert!(!names_item(&nfd, "synthetic-001", unused));
        assert!(!names_item("Synthetic-001", "synthetic-001", unused));

        // Normalization can merge names. Compatibility forms stay apart.
        assert!(collisions([nfc.as_str(), "synthetic-001"].into_iter()).is_empty());
        assert!(collisions(["ﬁ", "fi"].into_iter()).is_empty());
        let names = [nfd.as_str(), "synthetic-001", nfc.as_str()];
        assert_eq!(collisions(names.into_iter()), HashSet::from([nfc.clone()]));
    }
}
