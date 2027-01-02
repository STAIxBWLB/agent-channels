use crate::{
    Error, Ledger, Manifest, Result, Workspace,
    workspace::{check_path, single},
};
use chrono::{DateTime, Local};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::HashSet,
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, tempdir_in};
use unicode_normalization::UnicodeNormalization;

pub struct Drop<'a> {
    pub file: &'a Path,
    pub channel: &'a str,
    pub provider_id: Option<&'a str>,
}

impl Drop<'_> {
    /// Check only the leaf name. Import still verifies the source and its contents.
    pub fn supported_name(file: &Path) -> bool {
        file.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(single)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Primary<'a> {
    File(&'a Path),
    Recorded { name: &'a str, bytes: &'a [u8] },
}

impl<'a> Primary<'a> {
    fn name(self) -> Result<&'a str> {
        let name = match self {
            Primary::File(path) => {
                if !path.symlink_metadata().map_err(|_| Error::Input)?.is_file() {
                    return Err(Error::Input);
                }
                path.file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(Error::Input)?
            }
            Primary::Recorded { name, .. } => name,
        };
        single(name).then_some(name).ok_or(Error::Input)
    }

    fn open(self) -> Result<(String, Box<dyn Read + 'a>)> {
        match self {
            Primary::File(path) => {
                let mut file = File::open(path)?;
                if !file.metadata()?.is_file() {
                    return Err(Error::Input);
                }
                let digest = stream_digest(&mut file, std::io::sink(), || Ok(()))?;
                file.rewind()?;
                Ok((digest, Box::new(file)))
            }
            Primary::Recorded { bytes, .. } => Ok((hash(bytes), Box::new(bytes))),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Drop,
    Replay,
    Download,
}

pub(crate) struct Bundle<'a> {
    pub origin: Origin,
    pub primary: Primary<'a>,
    pub channel: &'a str,
    pub provider_id: Option<&'a str>,
    pub mail: Option<&'a Mail>,
}

/// The keys under which another collector may have recorded this mail
/// message. They only stop a write. The candidate's own key stays the one
/// that identifies, recovers and records it.
pub(crate) struct Mail {
    native: Vec<String>,
    internet: Option<String>,
    thread: Option<String>,
}

enum Named {
    Message,
    Thread,
}

impl Mail {
    pub fn new(provider: &str, id: &str, internet: Option<&str>, thread: Option<&str>) -> Self {
        let gmail = provider == "gws";
        let mut native = vec![format!("{provider}:{id}")];
        if gmail {
            native.push(format!("gmail:{id}"));
        }
        Self {
            native,
            internet: internet.map(message_id).filter(|s| !s.is_empty()),
            thread: thread
                .filter(|_| gmail)
                .map(|id| format!("gmail-thread:{id}")),
        }
    }

    // Native IDs compare exactly and belong to one mailbox. A Message-ID
    // names the same message in every mailbox. A thread key names a
    // conversation, so it cannot prove that this message was taken in.
    fn named(&self, key: &str) -> Option<Named> {
        let internet = || {
            let (prefix, id) = key.split_once(':')?;
            (matches!(prefix, "gws" | "mso" | "message-id" | "msgid")
                && self.internet.as_ref() == Some(&message_id(id)))
            .then_some(())
        };
        if self.native.iter().any(|native| native == key) || internet().is_some() {
            Some(Named::Message)
        } else {
            (self.thread.as_deref() == Some(key)).then_some(Named::Thread)
        }
    }
}

fn message_id(raw: &str) -> String {
    let id: String = raw.split_whitespace().collect();
    id.trim_start_matches('<')
        .trim_end_matches('>')
        .to_lowercase()
}

impl<'a> From<Drop<'a>> for Bundle<'a> {
    fn from(input: Drop<'a>) -> Self {
        Self {
            origin: Origin::Drop,
            primary: Primary::File(input.file),
            channel: input.channel,
            provider_id: input.provider_id,
            mail: None,
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Imported,
    Recovered,
    Duplicate,
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Each pass over drop or recovery bytes uses one 64 KiB buffer plus the
// SHA-256 state. Workspace metadata and the receipt log are separate from
// this bound. Hash the copy again before publication to catch source changes.
const CHUNK: usize = 64 * 1024;

pub(crate) fn stream_digest(
    mut input: impl Read,
    mut output: impl Write,
    chunk: impl Fn() -> Result<()>,
) -> Result<String> {
    let mut buffer = [0; CHUNK];
    let mut digest = Sha256::new();
    loop {
        let n = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        digest.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
        chunk()?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(crate) fn create_dir(dir: &Path) -> Result<()> {
    if !dir.try_exists()? {
        let parent = dir.parent().ok_or(Error::Config)?;
        create_dir(parent)?;
        fs::create_dir_all(dir)?;
        sync_dir(parent)?;
    }
    Ok(())
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

// A retry with a provider ID may carry replacement bytes. The recovered
// receipt would point to the original published files, not the retry.
fn matches_published_digest(item: &Manifest, value: &str) -> bool {
    let digest = match value.split_once(':') {
        Some((tag, hash)) if tag.eq_ignore_ascii_case("sha256") => hash,
        Some(_) => return false,
        None => value,
    };
    digest.len() == 64
        && item.data()["files"].as_sequence().is_some_and(|files| {
            files.iter().any(|file| {
                file["sha256"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(digest))
            })
        })
}

fn identities(row: &serde_json::Value) -> impl Iterator<Item = &str> {
    [
        row["id"].as_str(),
        row["item_id"].as_str(),
        row["dedupe_key"].as_str(),
    ]
    .into_iter()
    .flatten()
    .chain(
        row["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str()),
    )
}

// Compute both forms of identity. A native drop can match historical
// digest evidence even when its new receipt would use a provider key.
struct Candidate<'a> {
    provider: &'a str,
    native: Option<&'a str>,
    channel: &'a str,
    digest: String,
    digest_key: String,
    key: String,
    id: String,
    received_at: String,
}

impl<'a> Candidate<'a> {
    fn read(
        input: &Bundle<'a>,
        provider: &'a str,
        template: &str,
        now: &DateTime<Local>,
    ) -> Result<(Self, Box<dyn Read + 'a>)> {
        // Reuse the opened file for ordinary drops. A bounded recording
        // goes straight to the locked writer without a plaintext input file.
        let (digest, reader) = input.primary.open()?;
        let digest_key = format!("sha256:{digest}");
        let key = match input.provider_id {
            Some(id) => format!("{provider}:{id}"),
            None => digest_key.clone(),
        };
        let id = template
            .replace("{date}", &now.format("%y%m%d").to_string())
            .replace("{channel}", input.channel)
            .replace("{slug}", &hash(key.as_bytes())[..24]);
        Ok((
            Self {
                provider,
                native: input.provider_id,
                channel: input.channel,
                digest,
                digest_key,
                key,
                id,
                received_at: now.to_rfc3339(),
            },
            reader,
        ))
    }

    // Unqualified legacy IDs require an explicit provider match. Never
    // reinterpret a qualified key as a different, unqualified ID.
    fn matches(&self, key: &str, provider: &str) -> bool {
        key == self.key
            || (provider == self.provider && !key.contains(':') && self.native == Some(key))
    }

    fn matches_item(&self, item: &Manifest) -> bool {
        self.matches(item.field("dedupe_key"), item.field("provider"))
    }

    // A status or action can contradict a proposed write, but cannot prove
    // intake. In particular, never return Duplicate on this evidence alone.
    fn legacy_overlap(&self, row: &serde_json::Value, pending: Option<&Manifest>) -> bool {
        let mut identities = identities(row).peekable();
        // Routing evidence without any identity cannot disambiguate writes
        // on that channel. Neither filenames nor file counts identify items.
        if identities.peek().is_none() {
            return row["channel"] == self.channel
                || pending.is_some_and(|m| row["channel"] == m.field("channel"));
        }
        identities.any(|value| {
            value == self.id
                || pending.is_some_and(|m| value == m.field("id"))
                || value == self.key
                || value.eq_ignore_ascii_case(&self.digest_key)
                || value.eq_ignore_ascii_case(&self.digest)
                || (Some(value) == self.native
                    && row["provider"].as_str().is_none_or(|p| p == self.provider))
                || pending.is_some_and(|m| matches_published_digest(m, value))
        })
    }
}

impl Workspace {
    /// Hold this handle for the entire read/check/publish transaction.
    pub fn lock(&self) -> Result<File> {
        self.lock_checked(|| Ok(()))
    }

    fn lock_checked(&self, state_ready: impl FnOnce() -> Result<()>) -> Result<File> {
        check_path(&self.state)?;
        create_dir(&self.state)?;
        state_ready()?;
        let lock_path = self.state.join("achan.lock");
        check_path(&lock_path)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.lock()?;
        Ok(lock)
    }

    /// A digest-only record cannot identify a provider event. It blocks every
    /// later native ID with the same bytes across all channels and providers.
    /// There is no in-tool resolution. Without such a record, distinct native
    /// IDs may share bytes.
    /// Drop payloads are streamed with a 64 KiB buffer, including during replay.
    pub fn import(&self, input: Drop<'_>) -> Result<Outcome> {
        self.import_checked(input, |_| Ok(()))
    }

    /// Copy supporting files under the primary's identity. Never append to
    /// a published item or silently ignore new files on a duplicate request.
    pub fn import_files(&self, input: Drop<'_>, extra: &[(String, PathBuf)]) -> Result<Outcome> {
        if extra.is_empty() {
            return self.import(input);
        }
        // Readers stay open through publication, keeping the source identity
        // stable across both hashing passes. Bound the file descriptors.
        if extra.len() > 63 {
            return Err(Error::Input);
        }
        check_path(input.file)?;
        let mut sources = Vec::new();
        for (role, path) in extra {
            if !matches!(
                role.as_str(),
                "attachment" | "sidecar" | "metadata" | "preview" | "transcript"
            ) {
                return Err(Error::Input);
            }
            check_path(path)?;
            sources.push((role.as_str(), Primary::File(path)));
        }
        self.import_group(input.into(), &sources, || Ok(()), |_| Ok(()))
    }

    // The test callback can interrupt the real writer, without a runtime
    // environment switch or a second, simulated implementation.
    fn import_checked(
        &self,
        input: Drop<'_>,
        step: impl Fn(&str) -> Result<()>,
    ) -> Result<Outcome> {
        self.import_transaction(input.into(), None, || Ok(()), step)
    }

    // A collected attachment is already a private, verified byte snapshot.
    // Publish it in the same raw directory and under the same receipt as
    // its message. Existing drop callers keep their single-file contract.
    pub(crate) fn import_bundle<'a>(
        &self,
        input: impl Into<Bundle<'a>>,
        attachment: Option<&[u8]>,
        recheck: impl FnOnce() -> Result<()>,
    ) -> Result<Outcome> {
        self.import_transaction(input.into(), attachment, recheck, |_| Ok(()))
    }

    fn import_transaction(
        &self,
        input: Bundle<'_>,
        attachment: Option<&[u8]>,
        recheck: impl FnOnce() -> Result<()>,
        step: impl Fn(&str) -> Result<()>,
    ) -> Result<Outcome> {
        let support = attachment.map(|bytes| {
            (
                "attachment",
                Primary::Recorded {
                    name: "attachment.bin",
                    bytes,
                },
            )
        });
        self.import_group(input, support.as_slice(), recheck, step)
    }

    fn import_group(
        &self,
        input: Bundle<'_>,
        support: &[(&str, Primary<'_>)],
        recheck: impl FnOnce() -> Result<()>,
        step: impl Fn(&str) -> Result<()>,
    ) -> Result<Outcome> {
        let channel = self.channels.get(input.channel).ok_or(Error::Channel)?;
        let name = input.primary.name()?;
        let mut names = HashSet::new();
        for source in std::iter::once(input.primary).chain(support.iter().map(|s| s.1)) {
            if !names.insert(source.name()?.to_lowercase().nfc().collect::<String>()) {
                return Err(Error::Input);
            }
        }
        if !single(input.channel)
            || channel.provider.trim().is_empty()
            || channel.kind.trim().is_empty()
            || input.provider_id.is_some_and(|s| s.trim().is_empty())
        {
            return Err(Error::Input);
        }
        // One time for both reads, so midnight cannot change the item ID.
        let now = Local::now();
        let read = || -> Result<_> {
            let (receipts, _, items) = self.read(false)?;
            let (candidate, reader) =
                Candidate::read(&input, &channel.provider, &self.template, &now)?;
            let pending = items.iter().find(|item| candidate.matches_item(item));
            if receipts
                .rows()
                .iter()
                .any(|row| row.get("event").is_none() && candidate.legacy_overlap(row, pending))
            {
                return Err(Error::Conflict);
            }
            Ok((receipts, items, candidate, reader))
        };
        // Only a digest *identity* is ambiguous. A matching attachment hash
        // on a different provider event does not identify this native drop.
        let ambiguous = |candidate: &Candidate, key: &str| {
            input.provider_id.is_some() && key.eq_ignore_ascii_case(&candidate.digest_key)
        };
        // A standalone file may already be part of a provider-keyed bundle.
        // Prefer exact pending keys below so replay can still repair a receipt.
        let carried = |candidate: &Candidate, doc: &serde_norway::Value| {
            input.provider_id.is_none()
                && doc["files"].as_sequence().is_some_and(|files| {
                    files.iter().any(|file| {
                        file["sha256"]
                            .as_str()
                            .is_some_and(|hash| hash.eq_ignore_ascii_case(&candidate.digest))
                    })
                })
        };
        // Whether a receipt or a terminal item already settles the candidate.
        // Receipts come first, so an unreadable terminal item cannot hide them.
        let known = |receipts: &Ledger, items: &[Manifest], candidate: &Candidate| {
            // This item is already published, so another key cannot prevent
            // it. Replay must still be able to repair its receipt.
            let mail = input
                .mail
                .filter(|_| !items.iter().any(|item| candidate.matches_item(item)));
            // Any key that names the message settles it, in any place. A
            // thread key counts only if none does.
            let held = Cell::new(false);
            let named = |key: &str| match mail.and_then(|mail| mail.named(key)) {
                Some(Named::Message) => true,
                Some(Named::Thread) => {
                    held.set(true);
                    false
                }
                None => false,
            };
            if receipts.rows().iter().any(|r| {
                r.get("event").is_some()
                    && candidate.matches(
                        r["dedupe_key"].as_str().unwrap_or_default(),
                        r["provider"].as_str().unwrap_or_default(),
                    )
            }) {
                return Ok(true);
            }
            if receipts
                .rows()
                .iter()
                .filter(|r| r.get("event").is_some())
                .filter_map(|r| r["dedupe_key"].as_str())
                .chain(items.iter().map(|m| m.field("dedupe_key")))
                .any(named)
            {
                return Ok(true);
            }
            if receipts
                .rows()
                .iter()
                .filter_map(|r| r["dedupe_key"].as_str())
                .chain(items.iter().map(|m| m.field("dedupe_key")))
                .any(|key| ambiguous(candidate, key))
            {
                return Err(Error::AmbiguousIdentity);
            }
            // Legacy intake rows may lack a dedupe key. The one pending item
            // they record needs no terminal lookup either.
            let mut found = items.iter().filter(|item| candidate.matches_item(item));
            let pending = match (found.next(), found.next()) {
                (Some(item), None) => {
                    item.field("status") == "pending"
                        && receipts.rows().iter().any(|row| {
                            row["item_id"] == item.field("id")
                                && matches!(row["event"].as_str(), Some("intake" | "ingest"))
                        })
                }
                (None, _) => items.iter().any(|item| carried(candidate, item.data())),
                _ => false,
            };
            if pending {
                return Ok(true);
            }
            if self.settled(&candidate.id, |doc| {
                let key = doc["dedupe_key"].as_str().unwrap_or_default();
                if ambiguous(candidate, key) {
                    return Err(Error::AmbiguousIdentity);
                }
                Ok(
                    candidate.matches(key, doc["provider"].as_str().unwrap_or_default())
                        || carried(candidate, doc)
                        || named(key),
                )
            })? {
                return Ok(true);
            }
            // As in legacy_overlap, a status row contradicts a write but
            // cannot prove intake.
            if receipts
                .rows()
                .iter()
                .filter(|row| row.get("event").is_none())
                .flat_map(identities)
                .any(named)
            {
                return Err(Error::Conflict);
            }
            if held.get() {
                return Err(Error::AmbiguousIdentity);
            }
            Ok(false)
        };
        // Without a writer lock yet, refuse a conflict or an unreadable item
        // before creating one. This preflight never authorizes a write:
        // reload and recheck everything under the exclusive lock.
        if !self.state.join("achan.lock").try_exists()? {
            let (receipts, items, candidate, _) = read()?;
            known(&receipts, &items, &candidate)?;
        }
        let _lock = self.lock_checked(|| step("state"))?;
        step("lock")?;
        recheck()?;
        let (receipts, items, candidate, reader) = read()?;
        let id = candidate.id.as_str();
        let duplicate = known(&receipts, &items, &candidate)?;
        let local_group = matches!(support.first(), Some((_, Primary::File(_))));
        if duplicate && !local_group {
            return Ok(Outcome::Duplicate);
        }
        let mut readers = vec![(name, reader)];
        let mut files = vec![
            json!({"path":format!("{}/{name}", self.raw), "role":"primary",
            "mime":"application/octet-stream", "sha256":candidate.digest}),
        ];
        for (role, source) in support {
            let name = source.name()?;
            let (digest, reader) = source.open()?;
            readers.push((name, reader));
            files.push(json!({"path":format!("{}/{name}",self.raw), "role":role,
                "mime":"application/octet-stream","sha256":digest}));
        }
        if local_group {
            // The key names the primary. A receipt alone cannot prove which
            // companion files were staged. Verify the committed group as well.
            let incoming = serde_norway::to_value(&files).map_err(|_| Error::Manifest)?;
            if let Some(item) = items.iter().find(|item| candidate.matches_item(item)) {
                if item.data()["files"] != incoming {
                    return Err(Error::Conflict);
                }
                if duplicate {
                    self.verify_raw(item)?;
                }
            } else if duplicate
                && !self.any_terminal(|_, dir| {
                    let Some(data) = self.terminal_doc(dir)? else {
                        return Ok(false);
                    };
                    if data["schema"].as_str() != Some("inbox-item/v1")
                        || data["channel"].as_str() != Some(input.channel)
                        || data["provider"].as_str() != Some(candidate.provider)
                        || data["dedupe_key"].as_str() != Some(&candidate.key)
                        || data["files"] != incoming
                    {
                        return Ok(false);
                    }
                    Self::verify_files(dir, &incoming)?;
                    Ok(true)
                })?
            {
                return Err(Error::Conflict);
            }
            if duplicate {
                return Ok(Outcome::Duplicate);
            }
        }
        let mut found = items.iter().filter(|item| candidate.matches_item(item));
        let staged;
        let (item, outcome) = if let Some(item) = found.next() {
            if found.next().is_some() || item.field("status") != "pending" {
                return Err(Error::Conflict);
            }
            // Restore the receipt from the published manifest, never from
            // a possibly renamed or modified second copy of a provider drop.
            self.verify_raw(item)?;
            sync_dir(&self.pending)?;
            (item, Outcome::Recovered)
        } else {
            if !single(id)
                || self.pending.join(id).try_exists()?
                || receipts.rows().iter().any(|row| row["item_id"] == id)
            {
                return Err(Error::Conflict);
            }
            let source = match input.primary {
                Primary::File(path) => Some(path.canonicalize()?),
                Primary::Recorded { .. } => None,
            };
            let source_kind = channel
                .drop_paths
                .iter()
                .find_map(|p| {
                    source
                        .as_ref()?
                        .strip_prefix(self.root.join(p))
                        .ok()?
                        .parent()?
                        .iter()
                        .next()?
                        .to_str()
                })
                .unwrap_or_default();
            let kind = channel
                .source_kinds
                .get(source_kind)
                .unwrap_or(&channel.kind);
            let data = json!({
                "schema": "inbox-item/v1", "id": id, "status": "pending",
                "channel": input.channel, "provider": channel.provider, "kind": kind,
                "received_at": candidate.received_at, "dedupe_key": candidate.key,
                "source": {"uri": "", "original_name": name, "message_id": input.provider_id.unwrap_or_default(), "thread_id": ""},
                "files": files,
                "metadata": {"origin": input.origin, "source_kind": source_kind, "processing_hints": {}}
            });
            let yaml = serde_norway::to_string(&data).map_err(|_| Error::Manifest)?;
            staged = Manifest::parse(yaml.as_bytes())?;
            self.stage(&staged, readers, &step)?;
            (&staged, Outcome::Imported)
        };
        self.record(&receipts, item, &step)?;
        Ok(outcome)
    }

    pub(crate) fn verify_raw(&self, item: &Manifest) -> Result<()> {
        Self::verify_files(&self.pending.join(item.field("id")), &item.data()["files"])
    }

    fn verify_files(dir: &Path, files: &serde_norway::Value) -> Result<()> {
        let files = files.as_sequence().ok_or(Error::Manifest)?;
        if files.is_empty() {
            return Err(Error::Conflict);
        }
        for file in files {
            let path = Path::new(file["path"].as_str().ok_or(Error::Manifest)?);
            if !path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err(Error::Conflict);
            }
            let raw = dir.join(path);
            check_path(&raw)?;
            if !raw.is_file() {
                return Err(Error::Conflict);
            }
            let digest = stream_digest(File::open(raw)?, std::io::sink(), || Ok(()))?;
            if file["sha256"].as_str() != Some(&digest) {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    fn stage(
        &self,
        item: &Manifest,
        readers: Vec<(&str, Box<dyn Read + '_>)>,
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        create_dir(&self.pending)?;
        step("pending")?;
        // Keep private scratch files out of the item tree, even after abrupt exit.
        let stage = tempdir_in(&self.state)?;
        step("staging directory")?;
        let raw = stage.path().join(&self.raw);
        fs::create_dir(&raw)?;
        step("raw directory")?;
        for (i, (name, input)) in readers.into_iter().enumerate() {
            let mut copy = File::create_new(raw.join(name))?;
            let digest = stream_digest(input, &mut copy, || step("raw chunk"))?;
            if item.data()["files"][i]["sha256"].as_str() != Some(&digest) {
                return Err(Error::SourceChanged);
            }
            copy.sync_all()?;
        }
        step("raw file")?;
        sync_dir(&raw)?;
        save(&stage.path().join(&self.manifest), item.as_bytes())?;
        step("manifest")?;
        sync_dir(stage.path())?;
        fs::rename(stage.path(), self.pending.join(item.field("id")))?;
        step("publish item")?;
        sync_dir(&self.pending)?;
        sync_dir(&self.state)?;
        step("sync pending")
    }

    fn record(
        &self,
        receipts: &Ledger,
        item: &Manifest,
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        let id = item.field("id");
        let dest = self.receipt_dest(id)?;
        let row = json!({
            "schema": "inbox-receipt/v1", "event": "intake", "run_id": format!("intake:{id}"),
            "ts": item.field("received_at"), "item_id": id, "channel": item.field("channel"),
            "provider": item.field("provider"), "kind": item.field("kind"), "status": "pending",
            "dedupe_key": item.field("dedupe_key"), "source": "drop",
            "dest": dest
        });
        self.append_receipt(receipts, &row, step)
    }

    pub(crate) fn append_receipt(
        &self,
        receipts: &Ledger,
        row: &serde_json::Value,
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        let parent = self.receipts.parent().ok_or(Error::Config)?;
        create_dir(parent)?;
        step("receipt directory")?;
        let mut next = NamedTempFile::new_in(parent)?;
        step("receipt temp")?;
        let original = receipts.as_bytes();
        next.write_all(original)?;
        if !original.is_empty() && !original.ends_with(b"\n") {
            next.write_all(b"\n")?;
        }
        step("receipt prefix")?;
        serde_json::to_writer(&mut next, row).map_err(|_| Error::Io)?;
        next.write_all(b"\n")?;
        step("receipt row")?;
        #[cfg(unix)]
        if self.receipts.try_exists()? {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&self.receipts)?.permissions().mode() & 0o777;
            next.as_file()
                .set_permissions(fs::Permissions::from_mode(mode))?;
            step("receipt permissions")?;
        }
        next.as_file().sync_all()?;
        step("sync receipt")?;
        // A writer ignoring achan.lock may have appended even a partial row.
        // Compare raw bytes as late as possible before the rename.
        check_path(&self.receipts)?;
        let current = match fs::read(&self.receipts) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        if current != original {
            return Err(Error::Conflict);
        }
        next.persist(&self.receipts).map_err(|_| Error::Io)?;
        step("publish receipt")?;
        sync_dir(parent)?;
        step("sync state")
    }
}

#[cfg(test)]
#[path = "../../../tests/interrupt.rs"]
mod interrupt;

#[cfg(test)]
fn origin_workspace() -> (tempfile::TempDir, Workspace) {
    let tmp = crate::linkless_tempdir();
    fs::write(
        tmp.path().join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    let ws = Workspace::load(tmp.path()).unwrap();
    (tmp, ws)
}

#[test]
fn drop_origin_preserves_source_kind_and_receipt() {
    let (_tmp, ws) = origin_workspace();
    let dir = ws.root.join("drop/cloud/drive");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("note.txt");
    fs::write(&file, "synthetic note").unwrap();
    let extra = dir.join("extra.txt");
    fs::write(&extra, "synthetic attachment").unwrap();
    let input = Drop {
        file: &file,
        channel: "cloud",
        provider_id: Some("fixture"),
    };
    assert_eq!(
        ws.import_files(input, &[("attachment".into(), extra)]),
        Ok(Outcome::Imported)
    );
    let (ledger, _, items) = ws.read(true).unwrap();
    let metadata = &items[0].data()["metadata"];
    assert_eq!(metadata["origin"], "drop");
    assert_eq!(metadata["source_kind"], "drive");
    assert_eq!(items[0].field("kind"), "document");
    assert_eq!(ledger.rows()[0]["source"], "drop");
}

#[test]
fn legacy_origin_stays_unknown_through_recovery_and_filing() {
    let (tmp, ws) = origin_workspace();
    let root = tmp.path();
    let dir = ws.root.join("drop/incoming");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("note.txt");
    fs::write(&file, "synthetic note").unwrap();
    let input = || Drop {
        file: &file,
        channel: "incoming",
        provider_id: None,
    };
    assert_eq!(ws.import(input()), Ok(Outcome::Imported));
    let id = ws.pending_ids().unwrap().remove(0);
    let pending = ws.pending.join(&id);
    let path = pending.join(&ws.manifest);
    let mut old: serde_json::Value = serde_norway::from_slice(&fs::read(&path).unwrap()).unwrap();
    old["metadata"].as_object_mut().unwrap().remove("origin");
    let original = serde_norway::to_string(&old).unwrap();
    fs::write(&path, &original).unwrap();
    fs::remove_file(&ws.receipts).unwrap();
    assert_eq!(ws.import(input()), Ok(Outcome::Recovered));
    assert_eq!(ws.import(input()), Ok(Outcome::Duplicate));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let (ledger, _, items) = ws.read(true).unwrap();
    assert!(items[0].data()["metadata"].get("origin").is_none());
    assert_eq!(ledger.rows()[0]["source"], "drop");

    fs::write(root.join(".achan-filing"), "synthetic-v1\n").unwrap();
    fs::create_dir(root.join("projects")).unwrap();
    fs::write(
        pending.join(&ws.summary),
        r#"---
title: Note
description: A synthetic legacy item.
source: synthetic
received: "2026-12-31"
type: memo
project: demo
domain: projects
topics: ["[[projects]]"]
keywords: []
entities: []
---
## 요약
검증용 자료
## 핵심
원본 한 건
## 실행
보관
"#,
    )
    .unwrap();
    fs::write(
        pending.join(&ws.route),
        "## Destination (schema)\n- destination: projects/docs/\n- project: demo\n\
         - classification: info\n- confidence: high\n- rationale: synthetic\n",
    )
    .unwrap();
    let plan = ws.item_plan(&id).unwrap();
    let approved = plan["fingerprint"].as_str().unwrap();
    assert_eq!(ws.item_apply(&id, approved).unwrap()["reason"], "applied");
    let filed = ws.terminal[0].join(&id).join(&ws.manifest);
    let item = Manifest::parse(&fs::read(filed).unwrap()).unwrap();
    assert!(item.data()["metadata"].get("origin").is_none());
    let scan = ws.scan_drops(Some("incoming"), false).unwrap();
    assert_eq!(scan["channels"][0]["count"], 0);
    assert_eq!(ws.import(input()), Ok(Outcome::Duplicate));
}

#[test]
fn ledger_conflict_checks_bytes_and_propagates_read_errors() {
    let tmp = crate::linkless_tempdir();
    fs::write(
        tmp.path().join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    let ws = Workspace::load(tmp.path()).unwrap();
    let _lock = ws.lock().unwrap();
    let row = json!({"schema":"inbox-receipt/v1","event":"ingest","item_id":"old"});
    let original = row.to_string();
    let ledger = Ledger::parse(original.as_bytes(), crate::Log::Receipts).unwrap();
    let attempt = |change: &dyn Fn()| {
        fs::write(&ws.receipts, &original).unwrap();
        ws.append_receipt(&ledger, &row, &|step| {
            if step == "sync receipt" {
                change();
            }
            Ok(())
        })
    };
    // Same length, now malformed. Parsing the new bytes would hide the conflict.
    let changed = original.replace('}', " ");
    let result = attempt(&|| fs::write(&ws.receipts, &changed).unwrap());
    assert_eq!(result, Err(Error::Conflict));
    assert_eq!(fs::read_to_string(&ws.receipts).unwrap(), changed);

    let result = attempt(&|| fs::remove_file(&ws.receipts).unwrap());
    assert_eq!(result, Err(Error::Conflict));
    assert!(!ws.receipts.exists());

    let result = attempt(&|| {
        fs::remove_file(&ws.receipts).unwrap();
        fs::create_dir(&ws.receipts).unwrap();
    });
    assert_eq!(result, Err(Error::Io));
    assert!(ws.receipts.is_dir());
}

#[test]
fn intake_ledger_conflict_is_recoverable() {
    let tmp = crate::linkless_tempdir();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    let ws = Workspace::load(root).unwrap();
    let file = root.join("note.txt");
    fs::write(&file, "synthetic original").unwrap();
    let input = || Drop {
        file: &file,
        channel: "incoming",
        provider_id: None,
    };
    let foreign = r#"{"schema":"inbox-receipt/v1","event":"ingest","item_id":"other"}"#;
    let result = ws.import_checked(input(), |step| {
        if step == "sync receipt" {
            File::create_new(&ws.receipts)?.write_all(foreign.as_bytes())?;
        }
        Ok(())
    });
    assert_eq!(result, Err(Error::Conflict));
    assert_eq!(fs::read_to_string(&ws.receipts).unwrap(), foreign);
    assert_eq!(ws.import(input()).unwrap(), Outcome::Recovered);
    assert_eq!(ws.import(input()).unwrap(), Outcome::Duplicate);
    let (ledger, _, items) = ws.read(true).unwrap();
    assert_eq!(items.len(), 1);
    assert!(
        ledger
            .as_bytes()
            .starts_with(format!("{foreign}\n").as_bytes())
    );
    assert_eq!(ledger.rows().len(), 2);
    assert_eq!(ledger.rows()[1]["event"], "intake");
    assert_eq!(ledger.rows()[1]["item_id"], items[0].field("id"));
}

#[test]
fn kakao_recorded_bytes_stay_under_the_lock_and_are_removed_on_refusal() {
    for name in ["export.txt", "message.json"] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("workspace.config.yaml"),
            include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
        )
        .unwrap();
        let ws = Workspace::load(dir.path()).unwrap();
        let bytes = b"SYNTHETIC_BODY";
        let input = Bundle {
            origin: Origin::Replay,
            primary: Primary::Recorded { name, bytes },
            channel: "incoming",
            provider_id: (name == "message.json").then_some("fixture"),
            mail: None,
        };
        let result = ws.import_transaction(
            input,
            None,
            || Ok(()),
            |step| {
                if step == "raw file" {
                    let lock = File::open(ws.state.join("achan.lock")).unwrap();
                    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
                    let staged = fs::read_dir(&ws.state)
                        .unwrap()
                        .map(|entry| entry.unwrap().path())
                        .find(|path| path.is_dir())
                        .unwrap();
                    assert_eq!(fs::read(staged.join(&ws.raw).join(name)).unwrap(), bytes);
                    return Err(Error::SourceChanged);
                }
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::SourceChanged));
        assert_eq!(fs::read_dir(&ws.state).unwrap().count(), 1);
        assert!(ws.state.join("achan.lock").is_file());
        assert!(fs::read_dir(&ws.pending).unwrap().next().is_none());
        assert!(!ws.receipts.exists());
    }
}
