use crate::{
    Error, Ledger, Manifest, Result, Workspace,
    workspace::{check_path, single},
};
use chrono::Local;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    path::Path,
};
use tempfile::{NamedTempFile, tempdir_in};

pub struct Drop<'a> {
    pub file: &'a Path,
    pub channel: &'a str,
    pub provider_id: Option<&'a str>,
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

fn stream_digest(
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

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn create_dir(dir: &Path) -> Result<()> {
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

    // The test callback can interrupt the real writer, without a runtime
    // environment switch or a second, simulated implementation.
    fn import_checked(
        &self,
        input: Drop<'_>,
        step: impl Fn(&str) -> Result<()>,
    ) -> Result<Outcome> {
        let channel = self.channels.get(input.channel).ok_or(Error::Channel)?;
        if !single(input.channel)
            || channel.provider.trim().is_empty()
            || channel.kind.trim().is_empty()
            || input.provider_id.is_some_and(|s| s.trim().is_empty())
            || !input
                .file
                .symlink_metadata()
                .map_err(|_| Error::Input)?
                .is_file()
        {
            return Err(Error::Input);
        }
        let name = input
            .file
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| single(n))
            .ok_or(Error::Input)?;
        let _lock = self.lock_checked(|| step("state"))?;
        step("lock")?;

        let (receipts, _, items) = self.read(false)?;
        let mut file = File::open(input.file)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Input);
        }
        let digest = stream_digest(&mut file, std::io::sink(), || Ok(()))?;
        let digest_key = format!("sha256:{digest}");
        let key = match input.provider_id {
            Some(id) => format!("{}:{id}", channel.provider),
            None => digest_key.clone(),
        };
        // Unqualified legacy IDs require an explicit provider match. Never
        // reinterpret a qualified key as a different, unqualified ID.
        let matches = |candidate: &str, provider: &str| {
            candidate == key
                || (provider == channel.provider
                    && !candidate.contains(':')
                    && input.provider_id == Some(candidate))
        };
        if receipts.rows().iter().any(|r| {
            matches(
                r["dedupe_key"].as_str().unwrap_or_default(),
                r["provider"].as_str().unwrap_or_default(),
            )
        }) {
            return Ok(Outcome::Duplicate);
        }
        // Only a digest *identity* is ambiguous. A matching attachment hash
        // on a different provider event does not identify this native drop.
        let ambiguous = |candidate: &str| {
            input.provider_id.is_some() && candidate.eq_ignore_ascii_case(&digest_key)
        };
        if receipts
            .rows()
            .iter()
            .any(|r| r["dedupe_key"].as_str().is_some_and(ambiguous))
            || items.iter().any(|m| ambiguous(m.field("dedupe_key")))
        {
            return Err(Error::AmbiguousIdentity);
        }
        let mut found = items
            .iter()
            .filter(|m| matches(m.field("dedupe_key"), m.field("provider")));
        let now = Local::now();
        let id = self
            .template
            .replace("{date}", &now.format("%y%m%d").to_string())
            .replace("{channel}", input.channel)
            .replace("{slug}", &hash(key.as_bytes())[..24]);
        // A standalone file may already be part of a provider-keyed bundle.
        // Prefer exact pending keys below so replay can still repair a receipt.
        let carried = |doc: &serde_norway::Value| {
            input.provider_id.is_none()
                && doc["files"].as_sequence().is_some_and(|files| {
                    files.iter().any(|file| {
                        file["sha256"]
                            .as_str()
                            .is_some_and(|hash| hash.eq_ignore_ascii_case(&digest))
                    })
                })
        };
        if self.settled(&id, |doc| {
            let candidate = doc["dedupe_key"].as_str().unwrap_or_default();
            if ambiguous(candidate) {
                return Err(Error::AmbiguousIdentity);
            }
            Ok(matches(candidate, doc["provider"].as_str().unwrap_or_default()) || carried(doc))
        })? {
            return Ok(Outcome::Duplicate);
        }
        let staged;
        let (item, outcome) = if let Some(item) = found.next() {
            if found.next().is_some() || item.field("status") != "pending" {
                return Err(Error::Conflict);
            }
            // Legacy intake rows may lack a dedupe key.
            if receipts.rows().iter().any(|row| {
                row["item_id"] == item.field("id")
                    && matches!(row["event"].as_str(), Some("intake" | "ingest"))
            }) {
                return Ok(Outcome::Duplicate);
            }
            // Restore the receipt from the published manifest, never from
            // a possibly renamed or modified second copy of a provider drop.
            self.verify_raw(item)?;
            sync_dir(&self.pending)?;
            (item, Outcome::Recovered)
        } else {
            if items.iter().any(|item| carried(item.data())) {
                return Ok(Outcome::Duplicate);
            }
            if !single(&id)
                || self.pending.join(&id).try_exists()?
                || receipts.rows().iter().any(|row| row["item_id"] == id)
            {
                return Err(Error::Conflict);
            }
            let source = input.file.canonicalize()?;
            let source_kind = channel
                .drop_paths
                .iter()
                .find_map(|p| {
                    source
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
                "received_at": now.to_rfc3339(), "dedupe_key": key,
                "source": {"uri": "", "original_name": name, "message_id": input.provider_id.unwrap_or_default(), "thread_id": ""},
                "files": [{"path": format!("{}/{name}", self.raw), "role": "primary",
                    "mime": "application/octet-stream", "sha256": digest}],
                "metadata": {"source_kind": source_kind, "processing_hints": {}}
            });
            let yaml = serde_norway::to_string(&data).map_err(|_| Error::Manifest)?;
            staged = Manifest::parse(yaml.as_bytes())?;
            file.rewind()?;
            self.stage(&staged, name, file, &step)?;
            (&staged, Outcome::Imported)
        };
        self.record(&receipts, item, &step)?;
        Ok(outcome)
    }

    fn verify_raw(&self, item: &Manifest) -> Result<()> {
        let files = item.data()["files"].as_sequence().ok_or(Error::Manifest)?;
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
            let raw = self.pending.join(item.field("id")).join(path);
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
        name: &str,
        input: File,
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
        let mut copy = File::create_new(raw.join(name))?;
        let digest = stream_digest(input, &mut copy, || step("raw chunk"))?;
        if item.data()["files"][0]["sha256"].as_str() != Some(&digest) {
            return Err(Error::SourceChanged);
        }
        copy.sync_all()?;
        drop(copy);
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
        serde_json::to_writer(&mut next, &row).map_err(|_| Error::Io)?;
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
        next.persist(&self.receipts).map_err(|_| Error::Io)?;
        step("publish receipt")?;
        sync_dir(parent)?;
        step("sync state")
    }
}

#[cfg(test)]
#[path = "../../../tests/interrupt.rs"]
mod interrupt;
