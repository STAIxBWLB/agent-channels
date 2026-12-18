//! Immutable files first, source index second, receipt/checkpoint last.
//! Only a committed receipt authorizes a selection, including after a crash.
use super::*;
use crate::{Drop, Outcome, import::create_dir};
use sha2::{Digest, Sha256};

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
        if !exists(&file)? {
            return Ok(Self {
                scope: scope.into(),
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
            if let Some(first) = state.receipts.get(base)
                && prior
                    .insert(base.to_owned(), first)
                    .is_some_and(|other| other != first)
            {
                return Err(Error::Conflict);
            }
            if let Some(latest) = state.latest.get(base) {
                let handle = version(base, latest);
                if state.receipts.get(&handle) != Some(latest) {
                    return Err(Error::Conflict);
                }
                prior.insert(handle, latest);
            }
        }
        let handle = if prior
            .get(base)
            .is_some_and(|original| original.as_str() != receipt)
        {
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
            if binding.scope != self.binding.scope || compare::digest(&binding) != *expected {
                return Err(Error::Conflict);
            }
            binding.verified(&dir)?;
        }
        self.dir = Self::dir(session, &handle);
        let mut committed = false;
        for state in history {
            if let Some(saved) = state.receipts.get(&handle) {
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
        for row in rows {
            let mut env = if source.chat() {
                let Some(item) = chat::normalize(source, &row, &session.start, now, &roots)? else {
                    continue;
                };
                item
            } else {
                records::normalize(source, &row)?
            };
            let id = env["message"]["id"].as_str().ok_or(Error::Invalid)?;
            let handle = compare::digest((&scope, id));
            // Capture time belongs to the first observation, not a later
            // overlapping collection. Never erase a conflicting payload.
            if reuse && env["schema"] == "telegram-msg/v1" {
                let original = Artifact::dir(session, &handle).join("message.json");
                if exists(&original)? {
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
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<SourceResult> {
        let mut state = Progress::load(session, &self.scope, managed)?;
        let other = Progress::load(session, &self.scope, !managed)?;
        let mut report = self.report(0);
        let previous = state.receipts.len();
        let mut artifacts = Vec::new();
        // The whole source must validate before even its first artifact is installed.
        for (base, envelope) in report.handles.iter_mut().zip(&self.envelopes) {
            let mut item = Artifact::prepare(session, &self.scope, base, envelope)?;
            let digest = compare::digest(&item.binding);
            let handle = item.resolve(session, base, &digest, [&state, &other])?;
            if handle == *base {
                state.latest.remove(base);
            } else {
                state.latest.insert(base.clone(), digest.clone());
            }
            state.receipts.insert(handle.clone(), digest);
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
            if state.snapshot_digest.as_ref() != Some(&digest) || state.receipts.len() != previous {
                let mut cursor = self.cursor.clone();
                cursor["items_new"] = json!(state.receipts.len() - previous);
                state.cursor = Some(cursor);
                state.snapshot_digest = Some(digest);
            }
        }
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
        report.added = state.receipts.len() - previous;
        Ok(report)
    }
}

struct Selection {
    binding: Binding,
    channel: String,
    identity: String,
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
        if state.receipts.get(handle) == Some(&receipt) {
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
    Ok(Selection {
        binding,
        identity,
        channel: source.channel.clone(),
        message,
        attachment,
    })
}

pub fn stage(root: &Path, handle: &str) -> Result<Report> {
    if handle.len() != 64
        || !handle
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(Error::Unsafe);
    }
    let session = Session::open(root)?;
    let choice = selected(&session, handle)?;
    let input = Drop {
        file: &choice.message,
        channel: &choice.channel,
        provider_id: Some(&choice.identity),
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
                crate::Error::Input | crate::Error::Config | crate::Error::Channel => {
                    Error::Invalid
                }
                crate::Error::Manifest | crate::Error::Receipt | crate::Error::Cursor => {
                    Error::Digest
                }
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
    use super::super::tests::{change_task_status, fixture_for, tasks};
    use super::*;
    use std::fs;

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
    }
}
