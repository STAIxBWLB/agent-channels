//! Immutable files first, source index second, receipt/checkpoint last.
//! Only a committed receipt authorizes a selection, including after a crash.
use super::*;
use crate::{
    Outcome,
    import::{Bundle, Mail, Origin, Primary, create_dir},
};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, rc::Rc, time::SystemTime};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn encoded(value: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Invalid)?;
    if bytes.len() as u64 > compare::LIMIT {
        return Err(Error::OutputLimit);
    }
    Ok(bytes)
}
fn directory(dir: &Path) -> Result<()> {
    check_path(dir).map_err(|_| Error::Unsafe)?;
    create_dir(dir).map_err(|_| Error::Storage)
}
fn exists(path: &Path) -> Result<bool> {
    check_path(path).map_err(|_| Error::Unsafe)?;
    path.try_exists().map_err(|_| Error::Storage)
}
fn immutable(file: &Path, bytes: &[u8]) -> Result<()> {
    if exists(file)? {
        if compare::read(file)? != bytes {
            return Err(Error::Conflict);
        }
    } else {
        compare::publish_bytes(file, bytes, || Ok(()))?;
    }
    Ok(())
}

// The checkpoint owns a single root hash. Immutable pages written before
// its atomic replacement are unreachable until that checkpoint commits.
// Split by successive hex digits, so lookups never scan previous runs.
const INLINE_LIMIT: usize = 2048;
const LEAF_LIMIT: usize = 512;
// Bound retained generations even when every update rewrites the whole tree.
const MAX_SWEEP_SKIP: u64 = 4;

type Entries = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptHistory {
    Leaf(Entries),
    Branch(Entries),
}

impl ReceiptHistory {
    fn valid(&self) -> bool {
        match self {
            Self::Leaf(rows) => {
                rows.len() <= LEAF_LIMIT
                    && rows.iter().all(|(key, value)| {
                        valid_digest(key.strip_suffix(":latest").unwrap_or(key))
                            && valid_digest(value)
                    })
            }
            Self::Branch(links) => {
                (1..=16).contains(&links.len())
                    && links.iter().all(|(digit, child)| {
                        matches!(digit.as_bytes(), [b'0'..=b'9' | b'a'..=b'f'])
                            && valid_digest(child)
                    })
            }
        }
    }
}

#[derive(Default)]
struct Pages {
    dir: PathBuf,
    cache: RefCell<BTreeMap<String, Rc<ReceiptHistory>>>,
}

#[cfg(test)]
thread_local! { static PAGE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn matches_name(path: &Path, hash: &str) -> Result<bool> {
    match compare::read(path) {
        Ok(bytes) => Ok(sha(&bytes) == hash),
        // No page is this large, so an oversized file is a replacement.
        Err(compare::Failure::InvalidPage) => Ok(false),
        Err(failure) => Err(failure.into()),
    }
}

// NamedTempFile::new_in in compare::publish_bytes uses tempfile's
// default prefix and six random ASCII alphanumerics. Fail closed on drift.
fn stale_temp(name: &str, metadata: &std::fs::Metadata, locked_at: SystemTime) -> bool {
    name.strip_prefix(".tmp").is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    }) && metadata.is_file()
        && metadata.modified().is_ok_and(|time| time < locked_at)
}

impl Pages {
    fn read(&self, hash: &str) -> Result<Rc<ReceiptHistory>> {
        if let Some(page) = self.cache.borrow().get(hash) {
            return Ok(Rc::clone(page));
        }
        if !valid_digest(hash) {
            return Err(Error::Conflict);
        }
        #[cfg(test)]
        PAGE_READS.set(PAGE_READS.get() + 1);
        let file = self.dir.join(hash);
        let bytes = compare::read(&file).map_err(|failure| {
            // Only confirmed absence is a broken reference. Preserve link
            // refusals and permission or storage errors from the reader.
            if matches!(failure, compare::Failure::Storage)
                && file
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                Error::Digest
            } else {
                failure.into()
            }
        })?;
        if bytes.len() > 80 * 1024 || sha(&bytes) != hash {
            return Err(Error::Digest);
        }
        let page: ReceiptHistory = serde_json::from_slice(&bytes).map_err(|_| Error::Conflict)?;
        if !page.valid() {
            return Err(Error::Conflict);
        }
        let page = Rc::new(page);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(hash.into(), Rc::clone(&page));
        Ok(page)
    }

    fn lookup(&self, root: &str, key: &str) -> Result<Option<String>> {
        let mut hash = root.to_owned();
        for depth in 0..=64 {
            match self.read(&hash)?.as_ref() {
                ReceiptHistory::Leaf(rows) => return Ok(rows.get(key).cloned()),
                ReceiptHistory::Branch(links) => {
                    let digit = key.get(depth..=depth).ok_or(Error::Conflict)?;
                    let Some(child) = links.get(digit) else {
                        return Ok(None);
                    };
                    hash.clone_from(child);
                }
            }
        }
        Err(Error::Conflict)
    }

    // Read every retained branch before considering a single deletion.
    // Paths shared between generations are checked once at the same prefix.
    fn reachable(&self, roots: &[&str]) -> Result<BTreeSet<String>> {
        let mut seen = BTreeMap::new();
        let mut stack: Vec<_> = roots
            .iter()
            .map(|s| (s.to_string(), String::new()))
            .collect();
        while let Some((hash, prefix)) = stack.pop() {
            if let Some(first) = seen.get(&hash) {
                if first != &prefix {
                    return Err(Error::Conflict);
                }
                continue;
            }
            let page = self.read(&hash)?;
            match page.as_ref() {
                ReceiptHistory::Leaf(rows) => {
                    if rows.keys().any(|k| !k.starts_with(&prefix)) {
                        return Err(Error::Conflict);
                    }
                }
                ReceiptHistory::Branch(links) => {
                    if prefix.len() >= 64 {
                        return Err(Error::Conflict);
                    }
                    for (digit, child) in links {
                        stack.push((child.clone(), format!("{prefix}{digit}")));
                    }
                }
            }
            seen.insert(hash, prefix);
        }
        Ok(seen.into_keys().collect())
    }

    fn prune(
        &self,
        previous: Option<&str>,
        committed: &str,
        locked_at: SystemTime,
    ) -> Result<usize> {
        use std::fs;
        // Names and types alone can block a sweep. Check them all before
        // paying for a page read, as a blocked sweep repeats on every change.
        let mut pages = Vec::new();
        let mut temps = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|_| Error::Storage)? {
            let entry = entry.map_err(|_| Error::Storage)?;
            let hash = entry.file_name().into_string().map_err(|_| Error::Unsafe)?;
            if !entry.file_type().map_err(|_| Error::Storage)?.is_file() {
                return Err(Error::Unsafe);
            }
            if !valid_digest(&hash) {
                if stale_temp(
                    &hash,
                    &entry.metadata().map_err(|_| Error::Storage)?,
                    locked_at,
                ) {
                    temps.push(hash);
                    continue;
                }
                return Err(Error::Unsafe);
            }
            pages.push(hash);
        }
        // The cache was populated before publication and cannot attest to
        // files on disk after an interruption or an external restore.
        self.cache.borrow_mut().clear();
        let roots = [committed, previous.unwrap_or(committed)];
        let live = self.reachable(&roots)?;
        pages.retain(|hash| !live.contains(hash));
        for hash in &pages {
            // A digest-shaped filename alone never proves ownership. Both
            // retained trees passed, so keep this apart from their damage.
            let valid = match self.read(hash) {
                Ok(page) => sha(&encoded(page.as_ref())?) == *hash,
                Err(error @ (Error::Storage | Error::Unsafe)) => return Err(error),
                Err(_) => false,
            };
            if !valid {
                return Err(Error::Mismatch);
            }
        }
        for name in &temps {
            let path = self.dir.join(name);
            check_path(&path).map_err(|_| Error::Unsafe)?;
            let meta = path.symlink_metadata().map_err(|_| Error::Storage)?;
            if !stale_temp(name, &meta, locked_at) {
                return Err(Error::Unsafe);
            }
            fs::remove_file(path).map_err(|_| Error::Storage)?;
        }
        for hash in &pages {
            let path = self.dir.join(hash);
            // Still an unreferenced file, whatever changed it since the check.
            if !matches_name(&path, hash)? {
                return Err(Error::Mismatch);
            }
            fs::remove_file(path).map_err(|_| Error::Storage)?;
        }
        if !pages.is_empty() || !temps.is_empty() {
            crate::import::sync_dir(&self.dir).map_err(|_| Error::Storage)?;
        }
        Ok(live.len())
    }

    fn write(&self, page: ReceiptHistory) -> Result<String> {
        let bytes = encoded(&page)?;
        let hash = sha(&bytes);
        immutable(&self.dir.join(&hash), &bytes)?;
        Ok(hash)
    }

    // Only rewrite touched paths. Empty values clear a latest-version
    // override when a provider returns to the original content. A receipt
    // always has a digest and is never removed.
    fn update(&self, root: Option<&str>, mut changes: Entries, depth: usize) -> Result<String> {
        let old = root.map(|hash| self.read(hash)).transpose()?;
        let mut links = match old.as_deref() {
            Some(ReceiptHistory::Branch(links)) => links.clone(),
            page => {
                if let Some(ReceiptHistory::Leaf(rows)) = page {
                    for (k, v) in rows {
                        changes.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                changes.retain(|_, value| !value.is_empty());
                if changes.len() <= LEAF_LIMIT {
                    return self.write(ReceiptHistory::Leaf(changes));
                }
                BTreeMap::new()
            }
        };
        if depth >= 64 {
            return Err(Error::Conflict);
        }
        let mut parts = BTreeMap::<String, Entries>::new();
        for (key, value) in changes {
            let digit = key.get(depth..=depth).ok_or(Error::Conflict)?;
            parts
                .entry(digit.to_owned())
                .or_default()
                .insert(key, value);
        }
        for (digit, changes) in parts {
            let next = self.update(links.get(&digit).map(String::as_str), changes, depth + 1)?;
            links.insert(digit, next);
        }
        self.write(ReceiptHistory::Branch(links))
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_digest: Option<String>,
    receipts: BTreeMap<String, String>,
    // Only changed rows need an override. Old checkpoints hash exactly as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    latest: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sweep_in: Option<u64>,
    #[serde(skip)]
    pages: Pages,
    checksum: String,
}

impl Progress {
    fn path(session: &Session, scope: &str, managed: bool) -> PathBuf {
        let dir = session.ws.state.join("reads");
        let dir = if managed { dir } else { dir.join("manual") };
        dir.join(format!("{scope}.json"))
    }

    fn load(session: &Session, scope: &str, managed: bool) -> Result<Self> {
        let file = Self::path(session, scope, managed);
        let pages = Pages {
            dir: file.with_extension("history"),
            ..Pages::default()
        };
        if !exists(&file)? {
            return Ok(Self {
                scope: scope.into(),
                pages,
                ..Self::default()
            });
        }
        let mut state: Self = load_json(&file)?;
        let checksum = std::mem::take(&mut state.checksum);
        if scope != state.scope
            || state.cursor.is_some() != managed
            || state.snapshot_digest.is_some() != managed
            || compare::digest(&state) != checksum
        {
            return Err(Error::Conflict);
        }
        state.pages = pages;
        if let Some(root) = &state.history {
            if !state.receipts.is_empty() || !state.latest.is_empty() {
                return Err(Error::Conflict);
            }
            state.pages.read(root)?;
        } else if state
            .receipts
            .iter()
            .chain(&state.latest)
            .any(|(key, value)| !valid_digest(key) || !valid_digest(value))
        {
            return Err(Error::Conflict);
        }
        if let Some(ref cursor) = state.cursor {
            if cursor["scope"] != scope || cursor["schema"] != "sync-cursor/v1" {
                return Err(Error::Conflict);
            }
            if cursor["last_run_at"].as_str().ok_or(Error::Invalid)?
                > session.recording.now.as_str()
            {
                return Err(Error::Stale);
            }
        }
        Ok(state)
    }

    fn receipt(&self, handle: &str) -> Result<Option<String>> {
        if let Some(value) = self.receipts.get(handle) {
            return Ok(Some(value.clone()));
        }
        match &self.history {
            Some(root) => self.pages.lookup(root, handle),
            None => Ok(None),
        }
    }

    fn latest(&self, base: &str) -> Result<Option<String>> {
        if let Some(value) = self.latest.get(base) {
            return Ok((!value.is_empty()).then(|| value.clone()));
        }
        match &self.history {
            Some(root) => self.pages.lookup(root, &format!("{base}:latest")),
            None => Ok(None),
        }
    }

    fn record(&mut self, base: &str, handle: &str, receipt: &str) -> Result<bool> {
        let added = self.receipt(handle)?.is_none();
        if added {
            self.receipts.insert(handle.into(), receipt.into());
        }
        let next = (handle != base).then_some(receipt);
        if self.latest(base)?.as_deref() != next {
            if let Some(value) = next {
                self.latest.insert(base.into(), value.into());
            } else if self.history.is_some() {
                self.latest.insert(base.into(), String::new());
            } else {
                self.latest.remove(base);
            }
        }
        Ok(added)
    }

    // Amortize a complete verification across changes. A countdown is
    // only a scheduling hint, never evidence that a page is safe to unlink.
    fn sweep_due(&mut self) -> bool {
        // A legacy checkpoint may count garbage in its remaining interval.
        let left = self.sweep_in.unwrap_or(0).min(MAX_SWEEP_SKIP);
        self.sweep_in = left.checked_sub(1).filter(|n| *n > 0);
        left == 0
    }

    fn publish_history(&mut self, step: &impl Fn(&str) -> Result<()>) -> Result<()> {
        let entries = self.receipts.len() + self.latest.len();
        if entries == 0 || (self.history.is_none() && entries <= INLINE_LIMIT) {
            return Ok(());
        }
        let mut changes = std::mem::take(&mut self.receipts);
        for (base, value) in std::mem::take(&mut self.latest) {
            changes.insert(format!("{base}:latest"), value);
        }
        directory(&self.pages.dir)?;
        self.history = Some(self.pages.update(self.history.as_deref(), changes, 0)?);
        step("history")
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Binding {
    scope: String,
    message: String,
    file: Option<String>,
}

fn version(base: &str, receipt: &str) -> String {
    compare::digest(("achan-read-version/v1", base, receipt))
}

impl Binding {
    fn verified(&self, dir: &Path) -> Result<(Value, Option<Vec<u8>>)> {
        let data = compare::read(&dir.join("message.json"))?;
        if sha(&data) != self.message {
            return Err(Error::Digest);
        }
        let file = dir.join("attachment.bin");
        let attachment = match &self.file {
            Some(hash) => {
                let bytes = compare::read(&file)?;
                if sha(&bytes) != *hash {
                    return Err(Error::Digest);
                }
                Some(bytes)
            }
            None if exists(&file)? => return Err(Error::Digest),
            None => None,
        };
        Ok((
            serde_json::from_slice(&data).map_err(|_| Error::Invalid)?,
            attachment,
        ))
    }
}

struct Artifact {
    dir: PathBuf,
    binding: Binding,
    message: Vec<u8>,
    file: Option<Vec<u8>>,
}

impl Artifact {
    fn dir(session: &Session, handle: &str) -> PathBuf {
        session.ws.state.join("reads/artifacts").join(handle)
    }
    fn prepare(session: &Session, scope: &str, handle: &str, envelope: &Value) -> Result<Self> {
        let dir = Self::dir(session, handle);
        let mut body = envelope.clone();
        let file: Option<Vec<u8>> = body
            .as_object_mut()
            .ok_or(Error::Invalid)?
            .remove("bytes")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let message = encoded(&body)?;
        let binding = Binding {
            scope: scope.into(),
            message: sha(&message),
            file: file.as_deref().map(sha),
        };
        Ok(Self {
            dir,
            binding,
            message,
            file,
        })
    }
    // Manual and managed receipts share immutable files. Verify the first
    // version and both current selections before accepting any edit.
    fn resolve(
        &mut self,
        session: &Session,
        base: &str,
        receipt: &str,
        history: [&Progress; 2],
    ) -> Result<String> {
        let mut prior = BTreeMap::new();
        for state in history {
            if let Some(first) = state.receipt(base)?
                && prior
                    .insert(base.to_owned(), first.clone())
                    .is_some_and(|other| other != first)
            {
                return Err(Error::Conflict);
            }
            if let Some(latest) = state.latest(base)? {
                let handle = version(base, &latest);
                if state.receipt(&handle)?.as_ref() != Some(&latest) {
                    return Err(Error::Conflict);
                }
                prior.insert(handle, latest);
            }
        }
        // A crash can leave a partial base without a receipt in either
        // ledger. Resume identical bytes or give a revision its own handle.
        // Never replace the leftover or use it as authority to stage.
        let revised = match prior.get(base) {
            Some(first) => first != receipt,
            None if !prior.is_empty() => true,
            None => match self.verify_existing(false) {
                Ok(()) => return Ok(base.into()),
                Err(Error::Digest | Error::Conflict | Error::Invalid) => true,
                Err(error) => return Err(error),
            },
        };
        let handle = if revised {
            version(base, receipt)
        } else {
            base.to_owned()
        };
        for (old, expected) in prior {
            if old == handle {
                continue;
            }
            let dir = Self::dir(session, &old);
            let binding: Binding = load_json(&dir.join("binding.json"))?;
            if binding.scope != self.binding.scope || compare::digest(&binding) != expected {
                return Err(Error::Conflict);
            }
            binding.verified(&dir)?;
        }
        self.dir = Self::dir(session, &handle);
        let mut committed = false;
        for state in history {
            if let Some(saved) = state.receipt(&handle)? {
                if saved != receipt {
                    return Err(Error::Conflict);
                }
                committed = true;
            }
        }
        self.verify_existing(committed)?;
        Ok(handle)
    }
    fn verify_existing(&self, committed: bool) -> Result<()> {
        for (name, bytes) in [
            ("message.json", Some(self.message.as_slice())),
            ("attachment.bin", self.file.as_deref()),
        ] {
            let path = self.dir.join(name);
            if exists(&path)? {
                if Some(compare::read(&path)?.as_slice()) != bytes {
                    return Err(Error::Digest);
                }
            } else if committed && bytes.is_some() {
                return Err(Error::Digest);
            }
        }
        let path = self.dir.join("binding.json");
        if (committed || exists(&path)?) && load_json::<Binding>(&path)? != self.binding {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    fn write(&self, step: &impl Fn(&str) -> Result<()>) -> Result<()> {
        directory(&self.dir)?;
        immutable(&self.dir.join("message.json"), &self.message)?;
        step("message")?;
        if let Some(bytes) = &self.file {
            immutable(&self.dir.join("attachment.bin"), bytes)?;
            step("file")?;
        }
        immutable(&self.dir.join("binding.json"), &encoded(&self.binding)?)?;
        step("binding")
    }
}

pub(super) struct Batch {
    pub(super) envelopes: Vec<Value>,
    graph: Vec<Value>,
    handles: Vec<String>,
    index: Value,
    cursor: Value,
    scope: String,
}

impl Batch {
    pub(super) fn new(
        session: &Session,
        source: &Source,
        rows: Vec<Value>,
        reuse: bool,
    ) -> Result<Self> {
        let now = &session.recording.now;
        let scope = source.scope();
        let mut envelopes = Vec::new();
        let mut graph = Vec::new();
        let mut handles = Vec::new();
        let mut seen = BTreeMap::new();
        let mut budget = compare::LIMIT as usize;
        let roots = chat::channel_roots(source, &rows, &session.start, now)?;
        let telegram = if reuse && source.provider == "telegram" && source.chat() {
            Some([
                Progress::load(session, &scope, true)?,
                Progress::load(session, &scope, false)?,
            ])
        } else {
            None
        };
        for row in rows {
            let mut env = if source.chat() {
                let Some(item) = chat::normalize(source, &row, &session.start, now, &roots)? else {
                    continue;
                };
                item
            } else {
                records::normalize(source, &row).map_err(|e| match e {
                    Error::Digest => Error::DownloadDigest,
                    other => other,
                })?
            };
            let id = env["message"]["id"].as_str().ok_or(Error::Invalid)?;
            let handle = compare::digest((&scope, id));
            // Capture time belongs to the first observation, not a later
            // overlapping collection. Never erase a conflicting payload.
            if let Some(states) = &telegram {
                let mut committed = None;
                for state in states {
                    if state.receipt(&handle)?.is_some() {
                        committed = Some(handle.clone());
                        break;
                    }
                    if let Some(hash) = state.latest(&handle)? {
                        committed = Some(version(&handle, &hash));
                    }
                }
                if let Some(previous) = committed {
                    let original = Artifact::dir(session, &previous).join("message.json");
                    let first: Value = load_json(&original)?;
                    env["message"]["captured_at"] = first["message"]["captured_at"].clone();
                }
            }
            let bytes = encoded(&env)?;
            budget = budget.checked_sub(bytes.len()).ok_or(Error::OutputLimit)?;
            let hash = sha(&bytes);
            if let Some(old) = seen.insert(handle.clone(), hash.clone()) {
                if old != hash {
                    return Err(Error::Conflict);
                }
                continue;
            }
            if env["schema"] == "teams-msg/v1" {
                graph.push(row);
            }
            envelopes.push(env);
            handles.push(handle);
        }
        let index = if source.chat() {
            chat::index(source, &envelopes, &session.start, now, &roots)?
        } else {
            json!({"schema":"achan-record-index/v1","scope":scope,"handles":handles,"generated_at":now})
        };
        let kind = if source.chat() {
            if source.provider == "telegram" {
                "messages"
            } else {
                "teams"
            }
        } else {
            &source.operation
        };
        let cursor = json!({"schema":"sync-cursor/v1","channel":source.channel,"provider":source.provider,
            "source_kind":kind,"scope":scope,"last_run_at":now,"window_start":session.start,
            "window_end":now,"items_new":handles.len(),"messages_seen":handles.len()});
        Ok(Self {
            envelopes,
            graph,
            handles,
            index,
            cursor,
            scope,
        })
    }

    fn report(&self, added: usize) -> SourceResult {
        SourceResult {
            source: self.scope.clone(),
            count: self.handles.len(),
            handles: self.handles.clone(),
            added,
            error: None,
            cleanup: None,
        }
    }

    pub(super) fn check(&self, session: &Session, s: &Source) -> Result<SourceResult> {
        let expected: Value = load_json(
            &session
                .root
                .join("references")
                .join(format!("{}.json", s.key)),
        )?;
        let files: Vec<_> = self
            .handles
            .iter()
            .zip(&self.envelopes)
            .map(|(h, e)| Artifact::prepare(session, &self.scope, h, e).map(|a| a.binding.file))
            .collect::<Result<_>>()?;
        let proof =
            json!({"scope":self.scope,"handles":self.handles,"cursor":self.cursor,"files":files});
        if expected["proof"] != proof
            || expected["envelopes"].as_array() != Some(&self.envelopes)
            || (s.chat() && expected["index"] != self.index)
        {
            return Err(Error::Mismatch);
        }
        Ok(self.report(0))
    }

    // Teams readers resolve the file list relative to their private
    // index. Preserve the active window and its required channel roots.
    fn teams_files(&self, source: &Source, base: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let mut files = Vec::new();
        if self.graph.is_empty() {
            return Ok(files);
        }
        let names = self.index["surfaces"][0]["files"]
            .as_array()
            .ok_or(Error::Invalid)?;
        for name in names {
            let name = name.as_str().ok_or(Error::Invalid)?;
            let (dir, file) = name.split_once('/').ok_or(Error::Invalid)?;
            if !matches!(dir, "chats" | "channels") || !crate::workspace::single(file) {
                return Err(Error::Unsafe);
            }
            let path = base.join(dir).join(file);
            check_path(&path).map_err(|_| Error::Unsafe)?;
            let bytes = if file.ends_with(".members.json") {
                let roster: Vec<_> = source
                    .members
                    .iter()
                    .map(|(id, name)| json!({"userId":id,"displayName":name}))
                    .collect();
                encoded(&roster)?
            } else {
                encoded(&self.graph)?
            };
            files.push((path, bytes));
        }
        Ok(files)
    }

    pub(super) fn publish(
        &self,
        session: &Session,
        s: &Source,
        managed: bool,
        locked_at: SystemTime,
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<SourceResult> {
        let mut state = Progress::load(session, &self.scope, managed)?;
        let other = Progress::load(session, &self.scope, !managed)?;
        let mut report = self.report(0);
        let mut artifacts = Vec::new();
        // The whole source must validate before even its first artifact is installed.
        for (base, envelope) in report.handles.iter_mut().zip(&self.envelopes) {
            let mut item = Artifact::prepare(session, &self.scope, base, envelope)?;
            let digest = compare::digest(&item.binding);
            let handle = item.resolve(session, base, &digest, [&state, &other])?;
            report.added += usize::from(state.record(base, &handle, &digest)?);
            *base = handle;
            artifacts.push(item);
        }
        let base = session
            .ws
            .root
            .join("auto")
            .join(if s.operation.starts_with("teams.") {
                "mso/teams"
            } else {
                &s.provider
            });
        let folder = base.join(&self.scope);
        let index = folder.join("_index.json");
        let checkpoint = Progress::path(session, &self.scope, managed);
        let mut updated;
        let current = if !s.chat() && report.handles != self.handles {
            updated = self.index.clone();
            updated["handles"] = json!(report.handles);
            &updated
        } else {
            &self.index
        };
        let index_bytes = encoded(current)?;
        let mut files = Vec::new();
        if managed {
            check_path(&index).map_err(|_| Error::Unsafe)?;
            files = self.teams_files(s, &folder)?;
            // An exact replay reports zero additions without rewriting the
            // frozen cursor's original items_new count.
            let digest = compare::digest((current, &self.cursor));
            if state.snapshot_digest.as_ref() != Some(&digest) || report.added != 0 {
                let mut cursor = self.cursor.clone();
                cursor["items_new"] = json!(report.added);
                state.cursor = Some(cursor);
                state.snapshot_digest = Some(digest);
            }
        }
        let previous = state.history.clone();
        state.publish_history(step)?;
        let sweep = state.history != previous && state.sweep_due();
        state.checksum = compare::digest(&state);
        let bytes = encoded(&state)?;
        for item in artifacts {
            item.write(step)?;
        }
        if managed {
            for (file, data) in files {
                directory(file.parent().ok_or(Error::Unsafe)?)?;
                compare::publish_bytes(&file, &data, || Ok(()))?;
                step("teams_file")?;
            }
            directory(&folder)?;
            compare::publish_bytes(&index, &index_bytes, || Ok(()))?;
            step("index")?;
        }
        directory(checkpoint.parent().ok_or(Error::Unsafe)?)?;
        compare::publish_bytes(&checkpoint, &bytes, || Ok(()))?;
        step("checkpoint")?;
        if let Some(root) = state.history.as_deref()
            && sweep
        {
            // The checkpoint is already committed. Cleanup is best effort
            // within this scope and must never make the caller retry intake.
            // Keep the durable checkpoint due until both trees and the
            // directory have been verified and cleanup has finished.
            let pruned = match compare::read(&checkpoint) {
                Ok(saved) if saved == bytes => {
                    state.pages.prune(previous.as_deref(), root, locked_at)
                }
                // An oversized file is a replacement too.
                Ok(_) | Err(compare::Failure::InvalidPage) => Err(Error::Stale),
                Err(failure) => Err(failure.into()),
            };
            match pruned {
                Err(error) => report.cleanup = Some(error),
                Ok(live) if live >= 64 => {
                    state.sweep_in = Some((live as u64 / 64).min(MAX_SWEEP_SKIP));
                    state.checksum.clear();
                    state.checksum = compare::digest(&state);
                    if let Ok(rearmed) = encoded(&state) {
                        let _ = compare::publish_bytes(&checkpoint, &rearmed, || {
                            if compare::read(&checkpoint)? != bytes {
                                return Err(compare::Failure::Stale);
                            }
                            Ok(())
                        });
                    }
                }
                Ok(_) => {}
            }
        }
        Ok(report)
    }
}

struct Selection {
    binding: Binding,
    channel: String,
    identity: String,
    mail: Option<Mail>,
    message: PathBuf,
    attachment: Option<Vec<u8>>,
}

fn selected(session: &Session, handle: &str) -> Result<Selection> {
    let dir = Artifact::dir(session, handle);
    let binding: Binding = load_json(&dir.join("binding.json"))?;
    let source = session
        .recording
        .sources
        .iter()
        .find(|s| s.scope() == binding.scope)
        .ok_or(Error::Invalid)?;
    session.authorize(source, false)?;
    let receipt = compare::digest(&binding);
    let mut committed = false;
    for managed in [false, true] {
        let state = Progress::load(session, &binding.scope, managed)?;
        if state.receipt(handle)?.as_ref() == Some(&receipt) {
            committed = true;
            break;
        }
    }
    if !committed {
        return Err(Error::Incomplete);
    }
    let message = dir.join("message.json");
    let (envelope, attachment) = binding.verified(&dir)?;
    let id = envelope["message"]["id"].as_str().ok_or(Error::Invalid)?;
    let base = compare::digest((&binding.scope, id));
    if base != handle && version(&base, &receipt) != handle {
        return Err(Error::Conflict);
    }
    // Share intake identity across search, explicit read and automatic
    // collection. An account or resource change cannot collide with it.
    let identity = compare::digest((
        &source.provider,
        &source.account,
        &source.team,
        &source.resource,
        &envelope["schema"],
        id,
    ));
    let text = |field: &str| envelope["message"][field].as_str();
    let mail = (envelope["schema"] == "mail-msg/v1").then(|| {
        Mail::new(
            source.provider.as_str(),
            id,
            text("internet_message_id"),
            text("thread_id"),
        )
    });
    Ok(Selection {
        binding,
        identity,
        mail,
        channel: source.channel.clone(),
        message,
        attachment,
    })
}

pub fn stage(root: &Path, handle: &str) -> Result<Report> {
    if !valid_digest(handle) {
        return Err(Error::Unsafe);
    }
    let session = Session::open(root)?;
    let choice = selected(&session, handle)?;
    let input = Bundle {
        origin: Origin::Download,
        primary: Primary::File(&choice.message),
        channel: &choice.channel,
        provider_id: Some(&choice.identity),
        mail: choice.mail.as_ref(),
    };
    // Use the committed immutable file directly. The intake writer owns the
    // only lock and rechecks authorization, receipts and bytes before use.
    let mut recheck = None;
    let outcome = session
        .ws
        .import_bundle(input, choice.attachment.as_deref(), || {
            let result = Session::open(root)
                .and_then(|now| selected(&now, handle))
                .and_then(|fresh| {
                    if fresh.binding != choice.binding
                        || fresh.identity != choice.identity
                        || fresh.message != choice.message
                    {
                        return Err(Error::Conflict);
                    }
                    Ok(())
                });
            recheck = result.err();
            if recheck.is_some() {
                Err(crate::Error::SourceChanged)
            } else {
                Ok(())
            }
        })
        .map_err(|e| {
            recheck.unwrap_or(match e {
                crate::Error::Io => Error::Storage,
                crate::Error::Input
                | crate::Error::Config
                | crate::Error::MissingWorkspaceConfig
                | crate::Error::Channel => Error::Invalid,
                crate::Error::Manifest
                | crate::Error::Terminal { .. }
                | crate::Error::Receipt
                | crate::Error::Cursor => Error::Digest,
                _ => Error::Conflict,
            })
        })?;
    Ok(Report {
        ok: true,
        outcome: Some(if outcome == Outcome::Duplicate {
            "replayed"
        } else {
            "staged"
        }),
        ..Report::default()
    })
}

#[cfg(test)]
mod history_tests {
    use super::super::tests::{Replay, change_task_status, fixture_for, tasks};
    use super::*;
    use std::fs;

    #[test]
    fn download_origin_is_recorded_on_stage() {
        let tmp = fixture_for("drive.download");
        let root = tmp.path();
        let result = collect(root, "all", &Replay(root)).unwrap();
        let handle = &result.sources[0].handles[0];
        assert_eq!(stage(root, handle).unwrap().outcome, Some("staged"));
        assert_eq!(stage(root, handle).unwrap().outcome, Some("replayed"));
        let ws = Workspace::load(root).unwrap();
        let (ledger, _, items) = ws.read(true).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].data()["metadata"]["origin"], "download");
        assert_eq!(ledger.rows().len(), 1);
        assert_eq!(ledger.rows()[0]["source"], "drop");
    }

    #[test]
    fn read_cleanup_rechecks_cached_descendants_and_rejects_invalid_links() {
        let tmp = tempfile::tempdir().unwrap();
        let pages = Pages {
            dir: tmp.path().canonicalize().unwrap(),
            ..Pages::default()
        };
        let leaf = |digit: &str| {
            pages
                .write(ReceiptHistory::Leaf(BTreeMap::from([(
                    digit.repeat(64),
                    "b".repeat(64),
                )])))
                .unwrap()
        };
        let previous = leaf("a");
        let other = leaf("c");
        let orphan = leaf("f");
        let root = pages
            .write(ReceiptHistory::Branch(BTreeMap::from([
                ("a".into(), previous.clone()),
                ("c".into(), other.clone()),
            ])))
            .unwrap();
        pages.read(&other).unwrap();
        let missing = pages.dir.join(&other);
        let backup = fs::read(&missing).unwrap();
        fs::remove_file(&missing).unwrap();
        assert_eq!(
            pages.prune(None, &root, SystemTime::now()),
            Err(Error::Digest)
        );
        assert!(pages.dir.join(&orphan).exists());
        fs::write(missing, backup).unwrap();
        let invalid = pages
            .write(ReceiptHistory::Branch(BTreeMap::from([(
                "../escape".into(),
                other,
            )])))
            .unwrap();
        assert_eq!(
            pages.prune(None, &root, SystemTime::now()),
            Err(Error::Mismatch)
        );
        assert!(pages.dir.join(&orphan).exists());
        fs::remove_file(pages.dir.join(invalid)).unwrap();
        pages.prune(None, &root, SystemTime::now()).unwrap();
        assert!(!pages.dir.join(&orphan).exists());
        assert!(pages.dir.join(previous).is_file());
    }

    fn seed_history(root: &Path, managed: bool) -> (Session, String) {
        let session = Session::open(root).unwrap();
        let scope = tasks(root, managed).sources[0].source.clone();
        let mut state = Progress::load(&session, &scope, managed).unwrap();
        for i in 0..INLINE_LIMIT {
            state.receipts.insert(sha(&i.to_be_bytes()), "b".repeat(64));
        }
        state.checksum = compare::digest(&state);
        fs::write(
            Progress::path(&session, &scope, managed),
            encoded(&state).unwrap(),
        )
        .unwrap();
        assert!(tasks(root, managed).ok);
        (session, scope)
    }

    #[test]
    fn read_cleanup_recovers_writer_temp_only_after_a_complete_walk() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = seed_history(root, true);
        let state = Progress::load(&session, &scope, true).unwrap();
        let dir = state.pages.dir;
        let old = dir.join(state.history.unwrap());
        let (file, stale) = tempfile::NamedTempFile::new_in(&dir)
            .unwrap()
            .keep()
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(file);
        let unknown = dir.join(".tmpABC12!");
        fs::write(&unknown, b"foreign").unwrap();
        change_task_status(root, "completed");
        assert!(tasks(root, true).ok);
        assert!(stale.exists() && unknown.exists());
        fs::remove_file(unknown).unwrap();
        let recent = dir.join(".tmp123abc");
        fs::File::create(&recent)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
        change_task_status(root, "archived");
        assert!(tasks(root, true).ok);
        assert!(recent.exists() && stale.exists() && old.exists());
        fs::remove_file(recent).unwrap();
        change_task_status(root, "pending");
        assert!(tasks(root, true).ok);
        assert!(!stale.exists() && !old.exists());
    }

    fn large_history(root: &Path) -> (Session, String) {
        let (session, scope) = seed_history(root, true);
        let mut state = Progress::load(&session, &scope, true).unwrap();
        for i in INLINE_LIMIT..10000 {
            state.receipts.insert(sha(&i.to_be_bytes()), "b".repeat(64));
        }
        state.publish_history(&|_| Ok(())).unwrap();
        state.checksum = compare::digest(&state);
        fs::write(
            Progress::path(&session, &scope, true),
            encoded(&state).unwrap(),
        )
        .unwrap();
        (session, scope)
    }

    #[test]
    fn read_sweep_caps_legacy_countdowns_after_checksum_verification() {
        let tmp = fixture_for("tasks.list");
        let (session, scope) = seed_history(tmp.path(), true);
        let mut state = Progress::load(&session, &scope, true).unwrap();
        state.sweep_in = Some(1000);
        state.checksum = compare::digest(&state);
        fs::write(
            Progress::path(&session, &scope, true),
            encoded(&state).unwrap(),
        )
        .unwrap();
        let mut loaded = Progress::load(&session, &scope, true).unwrap();
        for _ in 0..MAX_SWEEP_SKIP {
            assert!(!loaded.sweep_due());
        }
        assert!(loaded.sweep_due());
    }

    #[test]
    fn read_sweep_interval_ignores_accumulated_garbage() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = large_history(root);
        let mut state = Progress::load(&session, &scope, true).unwrap();
        for run in 0..16 {
            // Model an interrupted batch leaving more than 64 immutable pages
            // before each successful change to the same live tree.
            for row in 0..80 {
                state
                    .pages
                    .write(ReceiptHistory::Leaf(BTreeMap::from([(
                        sha(format!("{run}-{row}").as_bytes()),
                        "c".repeat(64),
                    )])))
                    .unwrap();
            }
            let previous = state.history.unwrap();
            change_task_status(root, &format!("change{run}"));
            assert!(tasks(root, true).ok);
            state = Progress::load(&session, &scope, true).unwrap();
            let live = state
                .pages
                .reachable(&[&previous, state.history.as_ref().unwrap()])
                .unwrap()
                .len();
            let files = fs::read_dir(&state.pages.dir).unwrap().count();
            assert!(files <= 3 * live, "run {run}: {files} files, {live} live");
        }
    }

    #[test]
    fn read_sweep_retries_after_block_or_interruption() {
        for blocked in [true, false] {
            let tmp = fixture_for("tasks.list");
            let root = tmp.path();
            let (session, scope) = large_history(root);
            let state = Progress::load(&session, &scope, true).unwrap();
            let old = state.pages.dir.join(state.history.unwrap());
            assert!(fs::read_dir(&state.pages.dir).unwrap().count() >= 64);
            change_task_status(root, "completed");
            if blocked {
                let recent = state.pages.dir.join(".tmp123abc");
                fs::File::create(&recent)
                    .unwrap()
                    .set_modified(SystemTime::now() + std::time::Duration::from_secs(3600))
                    .unwrap();
                assert!(tasks(root, true).ok);
                fs::remove_file(recent).unwrap();
            } else {
                let result = execute_checked(root, Mode::Managed("all"), &Replay(root), |step| {
                    if step == "checkpoint" {
                        Err(Error::Storage)
                    } else {
                        Ok(())
                    }
                })
                .unwrap();
                assert_eq!(result.error, Some(Error::Storage));
            }
            let saved = Progress::load(&session, &scope, true).unwrap();
            let committed = saved.pages.dir.join(saved.history.unwrap());
            assert!(old.exists() && committed.exists());
            change_task_status(root, "archived");
            assert!(tasks(root, true).ok);
            assert!(!old.exists() && committed.exists(), "blocked={blocked}");
        }
    }

    #[test]
    fn read_blocked_sweep_is_cheap_and_reported() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = large_history(root);
        let state = Progress::load(&session, &scope, true).unwrap();
        let old = state.pages.dir.join(state.history.unwrap());
        let pages = fs::read_dir(&state.pages.dir).unwrap().count();
        assert!(pages > 256);
        let unknown = state.pages.dir.join(".DS_Store");
        fs::write(&unknown, "synthetic").unwrap();
        for status in ["completed", "archived"] {
            change_task_status(root, status);
            PAGE_READS.set(0);
            let report = tasks(root, true);
            let reads = PAGE_READS.get();
            assert!(report.ok && report.error.is_none());
            assert_eq!(report.sources[0].cleanup, Some(Error::Unsafe));
            assert!(reads < 32, "{reads} page reads for {pages} files");
            assert!(old.exists() && unknown.exists());
        }
        fs::remove_file(unknown).unwrap();
        change_task_status(root, "reopened");
        let report = tasks(root, true);
        assert!(report.ok && report.sources[0].cleanup.is_none());
        assert!(!old.exists());
    }

    #[test]
    fn read_unconfirmed_checkpoint_skips_cleanup_and_reports_it() {
        let oversized = vec![b' '; compare::LIMIT as usize + 1];
        for (replacement, cause) in [
            (Some(b"{}".as_slice()), Error::Stale),
            (Some(oversized.as_slice()), Error::Stale),
            (None, Error::Storage),
        ] {
            let tmp = fixture_for("tasks.list");
            let root = tmp.path();
            let (session, scope) = large_history(root);
            let state = Progress::load(&session, &scope, true).unwrap();
            let old = state.pages.dir.join(state.history.unwrap());
            let checkpoint = Progress::path(&session, &scope, true);
            change_task_status(root, "completed");
            let report = execute_checked(root, Mode::Managed("all"), &Replay(root), |step| {
                if step == "checkpoint" {
                    if let Some(bytes) = replacement {
                        fs::write(&checkpoint, bytes).unwrap();
                    } else {
                        fs::remove_file(&checkpoint).unwrap();
                    }
                }
                Ok(())
            })
            .unwrap();
            assert!(report.ok && report.error.is_none());
            assert_eq!(report.sources[0].cleanup, Some(cause));
            assert!(old.exists());
        }
    }

    #[test]
    fn read_replaced_history_file_no_longer_matches_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("page");
        let hash = sha(b"synthetic");
        fs::write(&path, b"synthetic").unwrap();
        assert_eq!(matches_name(&path, &hash), Ok(true));
        for bytes in [b"other".to_vec(), vec![b' '; compare::LIMIT as usize + 1]] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(matches_name(&path, &hash), Ok(false));
        }
        fs::remove_file(&path).unwrap();
        assert_eq!(matches_name(&path, &hash), Err(Error::Storage));
    }

    #[test]
    fn read_large_history_batches_full_sweeps() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = large_history(root);
        let state = Progress::load(&session, &scope, true).unwrap();
        let old = state.pages.dir.join(state.history.unwrap());
        let pages = fs::read_dir(&state.pages.dir).unwrap().count();
        assert!(pages > 256);
        change_task_status(root, "completed");
        assert!(tasks(root, true).ok);
        PAGE_READS.set(0);
        change_task_status(root, "archived");
        assert!(tasks(root, true).ok);
        let reads = PAGE_READS.get();
        assert!(old.exists());
        assert!(reads < 32, "{reads} page reads for {pages} files");
        for i in 0..10 {
            if !old.exists() {
                break;
            }
            change_task_status(root, &format!("status{i}"));
            assert!(tasks(root, true).ok);
        }
        assert!(!old.exists());
    }

    #[test]
    fn read_prunes_only_unreachable_pages_after_committing_two_generations() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = seed_history(root, true);
        let checkpoint = || Progress::load(&session, &scope, true).unwrap();
        let first = checkpoint();
        let pages = &first.pages;
        let first_hash = first.history.as_ref().unwrap();
        let first_page = pages.read(first_hash).unwrap();
        let ReceiptHistory::Branch(children) = first_page.as_ref() else {
            panic!("missing branch")
        };
        let file = |hash: &str| pages.dir.join(hash);
        let (manual, _) = seed_history(root, false);
        let separate = Progress::load(&manual, &scope, false).unwrap();
        let other = separate.pages.dir.join(separate.history.unwrap());
        let original = tasks(root, true).sources[0].handles[0].clone();
        change_task_status(root, "completed");
        let edited = tasks(root, true).sources[0].handles[0].clone();
        let second = checkpoint();
        let second_hash = second.history.as_ref().unwrap();
        assert_ne!(first_hash, second_hash);
        assert!(file(first_hash).exists());
        assert_eq!(stage(root, &edited).unwrap().outcome, Some("staged"));

        change_task_status(root, "archived");
        let interrupted = execute_checked(root, Mode::Managed("all"), &Replay(root), |step| {
            if step == "index" {
                Err(Error::Storage)
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(interrupted.error, Some(Error::Storage));
        assert_eq!(checkpoint().history, second.history);
        assert!(file(first_hash).exists());
        assert!(tasks(root, true).ok);
        let third = checkpoint();
        assert_ne!(third.history, second.history);
        assert!(!file(first_hash).exists());
        assert!(file(second_hash).exists() && file(third.history.as_ref().unwrap()).exists());
        assert!(other.is_file());
        let previous = third.pages.read(second_hash).unwrap();
        let ReceiptHistory::Branch(previous_children) = previous.as_ref() else {
            panic!("missing prior branch")
        };
        assert!(
            previous_children
                .values()
                .all(|child| file(child).is_file())
        );
        assert!(
            children
                .iter()
                .any(|(digit, child)| previous_children.get(digit) == Some(child))
        );
        assert!(
            children
                .iter()
                .any(|(digit, child)| previous_children.get(digit) != Some(child)
                    && !file(child).exists())
        );
        assert_eq!(stage(root, &original).unwrap().outcome, Some("replayed"));
        assert_eq!(stage(root, &edited).unwrap().outcome, Some("replayed"));
        assert!(tasks(root, true).ok);
        assert!(file(second_hash).exists());
    }

    #[test]
    fn read_cleanup_stops_before_unlinking_when_a_page_cannot_be_verified() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let (session, scope) = seed_history(root, true);
        let state = Progress::load(&session, &scope, true).unwrap();
        let dir = &state.pages.dir;
        let file = dir.join(state.history.unwrap());
        let bad = dir.join("f".repeat(64));
        fs::write(&bad, b"foreign data").unwrap();
        for name in ["completed", "archived"] {
            change_task_status(root, name);
            let report = tasks(root, true);
            assert!(report.ok);
            assert_eq!(report.sources[0].cleanup, Some(Error::Mismatch));
        }
        assert!(file.is_file());
        assert_eq!(fs::read(&bad).unwrap(), b"foreign data");
        fs::remove_file(&bad).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, &bad).unwrap();
            change_task_status(root, "open");
            assert!(tasks(root, true).ok);
            assert!(file.is_file());
            assert!(bad.is_symlink());
            fs::remove_file(&bad).unwrap();
        }
        // A subsequent successful change reclaims skipped generations.
        change_task_status(root, "pending");
        assert!(tasks(root, true).ok);
        assert!(!file.exists());
    }

    #[test]
    fn a_full_legacy_checkpoint_can_accept_a_new_version_without_erasing_evidence() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let first = tasks(root, true);
        let source = &first.sources[0];
        let old = &source.handles[0];
        let session = Session::open(root).unwrap();
        let file = Progress::path(&session, &source.source, true);
        let mut state = Progress::load(&session, &source.source, true).unwrap();
        // A receipt in the existing nonempty JSON map uses 134 bytes.
        let available = compare::LIMIT as usize - fs::metadata(&file).unwrap().len() as usize;
        for i in 0..available / 134 {
            state.receipts.insert(sha(&i.to_be_bytes()), "a".repeat(64));
        }
        state.checksum = compare::digest(&state);
        let bytes = encoded(&state).unwrap();
        assert!(bytes.len() + 134 > compare::LIMIT as usize);
        fs::write(&file, bytes).unwrap();
        change_task_status(root, "completed");
        let result = tasks(root, true);
        assert_eq!(result.error, None);
        assert_eq!(result.sources[0].added, 1);
        assert!(fs::metadata(&file).unwrap().len() < 4096);
        assert_eq!(tasks(root, true).sources[0].added, 0);
        assert_eq!(stage(root, old).unwrap().outcome, Some("staged"));
        let updated = &result.sources[0].handles[0];
        assert_eq!(stage(root, updated).unwrap().outcome, Some("replayed"));
        let migrated = Progress::load(&session, &source.source, true).unwrap();
        for i in [0, 101, available / 134 - 1] {
            let key = sha(&i.to_be_bytes());
            assert_eq!(
                migrated.receipt(&key).unwrap().as_ref(),
                state.receipts.get(&key)
            );
        }
    }

    #[test]
    fn rollover_keeps_pending_and_terminal_versions_verifiable_after_a_crash() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let first = tasks(root, true);
        let source = &first.sources[0];
        let original = &source.handles[0];
        change_task_status(root, "completed");
        let second = tasks(root, true);
        let edited = &second.sources[0].handles[0];
        assert_eq!(stage(root, edited).unwrap().outcome, Some("staged"));
        let session = Session::open(root).unwrap();
        let file = Progress::path(&session, &source.source, true);
        let mut legacy = Progress::load(&session, &source.source, true).unwrap();
        for i in 0..INLINE_LIMIT {
            legacy
                .receipts
                .insert(sha(&i.to_be_bytes()), "a".repeat(64));
        }
        legacy.checksum = compare::digest(&legacy);
        let prior = encoded(&legacy).unwrap();
        fs::write(&file, &prior).unwrap();
        change_task_status(root, "archived");
        for stop in ["history", "index"] {
            let report = execute_checked(root, Mode::Managed("all"), &Replay(root), |step| {
                if step == stop {
                    Err(Error::Storage)
                } else {
                    Ok(())
                }
            })
            .unwrap();
            assert_eq!(report.error, Some(Error::Storage));
            assert_eq!(fs::read(&file).unwrap(), prior);
            assert_eq!(stage(root, original).unwrap().outcome, Some("replayed"));
            assert_eq!(stage(root, edited).unwrap().outcome, Some("replayed"));
        }
        let index = root
            .join("inbox/auto/gws")
            .join(&source.source)
            .join("_index.json");
        let view: Value = load_json(&index).unwrap();
        let uncommitted = view["handles"][0].as_str().unwrap();
        assert_eq!(stage(root, uncommitted).unwrap_err(), Error::Incomplete);
        let resumed = tasks(root, true);
        assert_eq!(resumed.sources[0].added, 1);
        assert_eq!(resumed.sources[0].handles[0], uncommitted);
        assert_eq!(stage(root, edited).unwrap().outcome, Some("replayed"));
        let item = fs::read_dir(root.join("inbox/items/pending"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let done = root.join("inbox/items/done");
        fs::create_dir_all(&done).unwrap();
        fs::rename(item.path(), done.join(item.file_name())).unwrap();
        for status in ["open", "completed", "archived"] {
            change_task_status(root, status);
            let replay = tasks(root, true);
            assert_eq!(replay.error, None);
            assert_eq!(replay.sources[0].added, 0);
            let handle = &replay.sources[0].handles[0];
            assert_eq!(stage(root, handle).unwrap().outcome, Some("replayed"));
        }
        assert_eq!(
            fs::read_dir(root.join("inbox/items/pending"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            fs::read_to_string(root.join("inbox/_state/index.jsonl"))
                .unwrap()
                .lines()
                .count(),
            1
        );

        // Damage a child page containing the original receipt. No cursor
        // advances and no selection is authorized by the broken path.
        let bytes = fs::read(&file).unwrap();
        let progress = Progress::load(&session, &source.source, true).unwrap();
        let root_hash = progress.history.as_ref().unwrap();
        let root_page = progress.pages.read(root_hash).unwrap();
        let ReceiptHistory::Branch(children) = root_page.as_ref() else {
            panic!("missing shard")
        };
        let leaf = progress.pages.dir.join(&children[&original[..1]]);
        fs::remove_file(&leaf).unwrap();
        assert_eq!(stage(root, original).unwrap_err(), Error::Digest);
        assert_eq!(tasks(root, true).error, Some(Error::Digest));
        assert_eq!(fs::read(&file).unwrap(), bytes);
        fs::write(&leaf, b"{}").unwrap();
        assert_eq!(stage(root, original).unwrap_err(), Error::Digest);
        assert_eq!(tasks(root, true).error, Some(Error::Digest));
        assert_eq!(fs::read(file).unwrap(), bytes);
    }

    #[test]
    fn manual_history_is_independent_and_checked_by_managed_revisions() {
        let tmp = fixture_for("tasks.list");
        let root = tmp.path();
        let original = tasks(root, false);
        let source = &original.sources[0];
        let session = Session::open(root).unwrap();
        let checkpoint = Progress::path(&session, &source.source, false);
        let mut state = Progress::load(&session, &source.source, false).unwrap();
        for i in 0..INLINE_LIMIT {
            state.receipts.insert(sha(&i.to_be_bytes()), "a".repeat(64));
        }
        state.checksum = compare::digest(&state);
        fs::write(&checkpoint, encoded(&state).unwrap()).unwrap();
        assert_eq!(tasks(root, false).sources[0].added, 0);
        assert!(!Progress::path(&session, &source.source, true).exists());
        let manual = Progress::load(&session, &source.source, false).unwrap();
        let page = manual.pages.dir.join(manual.history.as_ref().unwrap());
        assert_eq!(
            stage(root, &source.handles[0]).unwrap().outcome,
            Some("staged")
        );
        change_task_status(root, "completed");
        let managed = tasks(root, true);
        assert_ne!(managed.sources[0].handles, source.handles);
        assert_eq!(managed.sources[0].added, 1);
        assert_eq!(
            tasks(root, false).sources[0].handles,
            managed.sources[0].handles
        );
        let current = Progress::load(&session, &source.source, false).unwrap();
        assert_ne!(manual.history, current.history);
        assert!(page.exists());
        let selected = current.pages.dir.join(current.history.as_ref().unwrap());
        fs::remove_file(&selected).unwrap();
        assert_eq!(stage(root, &source.handles[0]).unwrap_err(), Error::Digest);
        assert_eq!(tasks(root, true).error, Some(Error::Digest));
        fs::write(selected, b"corrupt").unwrap();
        assert_eq!(stage(root, &source.handles[0]).unwrap_err(), Error::Digest);
        assert_eq!(tasks(root, true).error, Some(Error::Digest));
    }
}
