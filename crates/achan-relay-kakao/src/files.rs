//! Recorded Save outcomes only. The claim reaches disk before the synthetic
//! input boundary. After interruption only independent confirmation may clear it.
use crate::{
    Error, Result, Session,
    bus::timestamp,
    cycle::time,
    storage::{digest, encode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    max_files: usize,
    max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: 8,
            max_bytes: 1024 * 1024,
        }
    }
}

impl Limits {
    pub(crate) fn check(&self, files: &[Capture], at: u64) -> Result<()> {
        self.validate()?;
        if files.len() > self.max_files {
            return Err(Error::Invalid);
        }
        let mut remaining = self.max_bytes;
        let mut ids = BTreeSet::new();
        for file in files {
            file.validate(at)?;
            remaining = remaining
                .checked_sub(file.size_bytes)
                .ok_or(Error::Invalid)?;
            if !ids.insert((&file.message_id, &file.sent_at)) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.max_files > 32 || self.max_bytes > 4 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Save,
    Confirm,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum SaveOutcome {
    Confirmed,
    Timeout,
    Incomplete,
    Uncertain,
    FocusLost,
    Protected,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    operation: Operation,
    outcome: SaveOutcome,
    message_id: String,
    sent_at: String,
    name: String,
    size_bytes: u64,
    sha256: String,
    content: Option<String>,
}

pub(crate) fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Capture {
    fn validate(&self, at: u64) -> Result<()> {
        self.message_id
            .strip_prefix("sha256:")
            .filter(|h| valid_hash(h))
            .ok_or(Error::Invalid)?;
        let sent = timestamp(&self.sent_at)?;
        if sent.timestamp_millis() > at as i64
            || self.name.is_empty()
            || self.name.len() > 255
            || self.name.trim() != self.name
            || self.name.starts_with('.')
            || self.name.ends_with('.')
            || self.name.contains(['/', '\\', ':'])
            || self.name.contains(char::is_control)
            || self.name.eq_ignore_ascii_case("verified.json")
            || !valid_hash(&self.sha256)
        {
            return Err(Error::Invalid);
        }
        match (&self.content, self.outcome) {
            (Some(bytes), SaveOutcome::Confirmed)
                if bytes.len() as u64 == self.size_bytes
                    && format!("{:x}", Sha256::digest(bytes.as_bytes())) == self.sha256 => {}
            (_, SaveOutcome::Confirmed) | (Some(_), _) => return Err(Error::Invalid),
            _ => {}
        }
        Ok(())
    }

    /// The one key and proof of a Save. The chat is the room's own name.
    fn claim(&self, slug: &str, chat: &str) -> Result<(String, String)> {
        let key = digest(&(slug, &self.message_id, &self.sent_at))?;
        let proof = digest(&(
            chat,
            &self.sent_at,
            &self.name,
            self.size_bytes,
            &self.sha256,
        ))?;
        Ok((key, proof))
    }

    pub(crate) fn listed(&self, slug: &str, chat: &str) -> Result<Listed> {
        let (key, proof) = self.claim(slug, chat)?;
        Ok(Listed {
            key,
            proof,
            confirm: self.operation == Operation::Confirm,
            confirmed: self.outcome == SaveOutcome::Confirmed,
        })
    }

    fn record(&self, session: &Session, slug: &str, chat: &str, at: u64) -> Result<Value> {
        let hash = self
            .message_id
            .strip_prefix("sha256:")
            .filter(|h| valid_hash(h))
            .ok_or(Error::Invalid)?;
        let sent = timestamp(&self.sent_at)?;
        let path = session.bus().join(format!(
            "messages/{slug}/{}-{}.json",
            sent.format("%Y-%m-%d/%H%M%S"),
            &hash[..8]
        ));
        let expected = json!({"message":{"id":self.message_id,"room_slug":slug,"chat":chat,"sent_at":self.sent_at}});
        let envelope = session
            .existing_message(&path, &expected)?
            .ok_or(Error::MissingCapture)?;
        let msg = &envelope["message"];
        if msg["attachments"] != json!([{"type":"file","name":self.name,"path":null}]) {
            return Err(Error::MessageIdentity);
        }
        Ok(json!({
            "schema":"kakao-file/v1","room_slug":slug,"chat":chat,
            "message_id":self.message_id,"sender":msg["sender"],"time_raw":sent.format("%H:%M").to_string(),
            "name":self.name,"size_bytes":self.size_bytes,"sha256":self.sha256,
            "saved_path":null,"captured_at":time(at)?,"adopted":false
        }))
    }
}

/// What a batch says about one file, as far as the ledger depends on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listed {
    key: String,
    proof: String,
    confirm: bool,
    confirmed: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pending {
    slug: String,
    proof: String,
    stopped_at: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct Claims {
    pending: BTreeMap<String, Pending>,
    completed: BTreeMap<String, String>,
    // v1 records omit sent_at. Verify the entire ordered manifest instead
    // of reconstructing occurrence keys from ambiguous public fields.
    manifest_sha: Option<String>,
    publishing: Option<(String, String)>,
}

fn manifest_sha(bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty()).then(|| format!("{:x}", Sha256::digest(bytes)))
}

impl Claims {
    /// No relay writes a ledger with a Save that is both open and confirmed.
    fn sound(self) -> Result<Self> {
        if self
            .pending
            .keys()
            .any(|key| self.completed.contains_key(key))
        {
            return Err(Error::Checkpoint);
        }
        Ok(self)
    }

    fn read(claims: &Value) -> Result<Self> {
        Self::deserialize(claims)
            .map_err(|_| Error::Checkpoint)?
            .sound()
    }

    fn commit_row(&mut self) -> Result<()> {
        let (key, sha) = self.publishing.take().ok_or(Error::Checkpoint)?;
        let pending = self.pending.remove(&key).ok_or(Error::Checkpoint)?;
        if self.completed.insert(key, pending.proof).is_some() {
            return Err(Error::Checkpoint);
        }
        self.manifest_sha = Some(sha);
        Ok(())
    }

    fn load(session: &Session) -> Result<Self> {
        match session.output(&session.local().join("file-claims.json"))? {
            Some(bytes) => {
                let (checksum, claims): (String, Self) =
                    serde_json::from_slice(&bytes).map_err(|_| Error::Checkpoint)?;
                if digest(&claims)? != checksum {
                    return Err(Error::Checkpoint);
                }
                claims.sound()
            }
            None => Err(Error::Checkpoint),
        }
    }

    fn save(&self, session: &Session, guard: &mut impl FnMut() -> Result<()>) -> Result<()> {
        session.put(
            &session.local().join("file-claims.json"),
            &encode(&(digest(self)?, self))?,
            false,
            guard,
        )
    }
}

// Create the ledger before pinning the first file batch. Once pinned, a
// missing ledger is lost evidence, never permission to start over.
pub(crate) fn initialize(session: &Session, guard: &mut impl FnMut() -> Result<()>) -> Result<()> {
    let path = session.local().join("file-claims.json");
    if session.output(&path)?.is_some() {
        Claims::load(session)?;
        return Ok(());
    }
    let empty = Claims::default();
    session.put(&path, &encode(&(digest(&empty)?, &empty))?, true, guard)
}

/// Check a claim ledger against the published manifest without a session.
/// An unfinished publication has no safe meaning for another owner.
pub(crate) fn inspect(claims: Option<&Value>, manifest: &[u8]) -> Result<usize> {
    let claims = parsed(claims)?;
    if claims.publishing.is_some() || claims.manifest_sha != manifest_sha(manifest) {
        return Err(Error::Conflict);
    }
    Ok(claims.pending.len())
}

/// The same check while a batch is pinned. A row may be on the bus that the
/// ledger only announced so far. Then it is the last one, and the ledger
/// still fits the rows before it.
pub(crate) fn inspect_pinned(claims: Option<&Value>, manifest: &[u8]) -> Result<()> {
    let claims = parsed(claims)?;
    let announced = claims.publishing.map(|(_, sha)| sha);
    let rows = if announced.is_some() && announced == manifest_sha(manifest) {
        let end = manifest.len() - 1;
        let last = manifest[..end].iter().rposition(|b| *b == b'\n');
        &manifest[..last.map_or(0, |at| at + 1)]
    } else {
        manifest
    };
    if claims.manifest_sha != manifest_sha(rows) {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn parsed(claims: Option<&Value>) -> Result<Claims> {
    Ok(claims.map(Claims::read).transpose()?.unwrap_or_default())
}

/// Whether runs of one pinned batch, each interrupted anywhere, can lead from
/// `before` to `after`. The batch gives its rooms in the order of a run. This
/// walks the same steps as `capture`. Only the hash of a row that was not
/// announced before is unknown here. `inspect_pinned` checks it once the row
/// is on the bus.
pub(crate) fn only_moved_by(
    batch: &[(String, Vec<Listed>)],
    at: u64,
    before: Option<&Value>,
    after: Option<&Value>,
) -> bool {
    let (Ok(before), Ok(after)) = (parsed(before), parsed(after)) else {
        return false;
    };
    if before == after {
        return true;
    }
    // An announced row can be on the bus or not.
    let mut open = vec![(before.clone(), false)];
    if before.publishing.is_some() {
        open.push((before.clone(), true));
    }
    let mut next = 0;
    while let Some((mut claims, on_bus)) = open.get(next).cloned() {
        next += 1;
        let announced = claims.publishing.as_ref().map(|(_, sha)| sha.clone());
        let mut walk = Walk {
            batch,
            before: &before,
            after: &after,
            bus: announced
                .filter(|_| on_bus)
                .or_else(|| claims.manifest_sha.clone()),
            row: None,
            saved: claims.clone(),
            open: &mut open,
            found: false,
        };
        for (slug, files) in batch.iter().filter(|(_, files)| !files.is_empty()) {
            if advance(&mut claims, slug, at, files, &mut walk).is_err() {
                break;
            }
        }
        if walk.found {
            return true;
        }
    }
    false
}

/// A run without a bus. It collects every state an interruption can leave.
struct Walk<'a> {
    batch: &'a [(String, Vec<Listed>)],
    before: &'a Claims,
    after: &'a Claims,
    bus: Option<String>,
    row: Option<String>,
    saved: Claims,
    open: &'a mut Vec<(Claims, bool)>,
    found: bool,
}

impl Walk<'_> {
    /// A hash that is not known yet names the rows it stands for.
    fn fits(&self, sha: Option<&String>, found: Option<&String>) -> bool {
        match (sha, found) {
            (Some(sha), Some(found)) if sha.contains('+') => {
                let known = self.before.publishing.as_ref().map(|(_, sha)| sha);
                valid_hash(found)
                    && Some(found) != self.before.manifest_sha.as_ref()
                    && Some(found) != known
            }
            _ => sha == found,
        }
    }

    fn arrived(&self) -> bool {
        let (now, after) = (&self.saved, self.after);
        let split = |claims: &Claims| claims.publishing.clone().unzip();
        let ((key, sha), (after_key, after_sha)) = (split(now), split(after));
        now.pending == after.pending
            && now.completed == after.completed
            && key == after_key
            && self.fits(sha.as_ref(), after_sha.as_ref())
            && self.fits(now.manifest_sha.as_ref(), after.manifest_sha.as_ref())
            && (after_sha.is_none() || after_sha != after.manifest_sha)
    }

    /// No Save is ever lost or opened again.
    fn possible(&self) -> bool {
        let (now, after) = (&self.saved, self.after);
        now.completed
            .iter()
            .all(|(key, proof)| after.completed.get(key) == Some(proof))
            && now
                .pending
                .keys()
                .all(|key| after.pending.contains_key(key) || after.completed.contains_key(key))
    }

    /// Continue from here after an interruption. Of the open Saves, only one
    /// with a Confirm can still be closed.
    fn stop(&mut self) {
        let closes = |key: &String| {
            let mut files = self.batch.iter().flat_map(|(_, files)| files);
            files.any(|file| file.key == *key && file.confirm && file.confirmed)
        };
        let mut open = self.saved.pending.keys();
        let state = (self.saved.clone(), false);
        if open.all(|key| self.after.pending.contains_key(key) || closes(key))
            && !self.open.contains(&state)
        {
            self.open.push(state);
        }
    }
}

impl Output for Walk<'_> {
    fn check(&mut self) -> Result<()> {
        Ok(())
    }
    fn published(&self) -> Option<String> {
        self.bus.clone()
    }
    fn prepare(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
    fn append(&mut self, key: &str) -> Result<String> {
        // The same row after the same rows has the same hash.
        let sha = match &self.before.publishing {
            Some((row, sha)) if row == key && self.bus == self.before.manifest_sha => sha.clone(),
            _ => format!("{}+{key}", self.bus.as_deref().unwrap_or_default()),
        };
        self.row = Some(sha.clone());
        Ok(sha)
    }
    fn save(&mut self, claims: &Claims) -> Result<()> {
        self.saved = claims.clone();
        self.found = self.arrived();
        if self.found || !self.possible() {
            return Err(Error::Expired);
        }
        self.stop();
        Ok(())
    }
    fn publish(&mut self) -> Result<()> {
        // A run that stops here leaves the row for the next one to commit.
        // That is the state which this run saves next.
        self.bus = self.row.take();
        Ok(())
    }
}

pub(crate) fn import(
    session: &Session,
    claims: &Value,
    guard: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    Claims::read(claims)?.save(session, guard)
}

/// The exact bytes that import writes.
pub(crate) fn sealed(claims: &Value) -> Result<Vec<u8>> {
    let claims = Claims::read(claims)?;
    encode(&(digest(&claims)?, &claims))
}

/// A ledger file with a valid checksum, even if no relay would write it.
#[cfg(test)]
pub(crate) fn sealed_unchecked(claims: &Value) -> Vec<u8> {
    let claims = Claims::deserialize(claims).unwrap();
    encode(&(digest(&claims).unwrap(), &claims)).unwrap()
}

/// Every Save by key, with its proof and whether it was confirmed.
pub(crate) fn saves(claims: &Value) -> Result<BTreeMap<String, (String, bool)>> {
    let claims = Claims::read(claims)?;
    let done = claims.completed.into_iter().map(|(k, p)| (k, (p, true)));
    let open = claims.pending.into_iter();
    Ok(done
        .chain(open.map(|(k, p)| (k, (p.proof, false))))
        .collect())
}

/// The one written form, so equal ledgers compare equal.
pub(crate) fn normal(claims: &Value) -> Result<Value> {
    let claims = Claims::read(claims)?;
    Ok(json!(claims))
}

pub(crate) fn export(bytes: &[u8]) -> Result<Value> {
    let (checksum, claims): (String, Claims) =
        serde_json::from_slice(bytes).map_err(|_| Error::Checkpoint)?;
    if digest(&claims)? != checksum {
        return Err(Error::Checkpoint);
    }
    Ok(json!(claims.sound()?))
}

pub(crate) fn pending(session: &Session) -> Result<usize> {
    Ok(Claims::load(session)?.pending.len())
}

/// Where a run reads and writes. The gate walks the same steps without a bus.
trait Output {
    fn check(&mut self) -> Result<()>;
    /// The hash of the manifest as it is now.
    fn published(&self) -> Option<String>;
    /// Check one file against its message and keep its row.
    fn prepare(&mut self, file: usize) -> Result<()>;
    /// Add that row to the manifest in memory and return the new hash.
    fn append(&mut self, key: &str) -> Result<String>;
    fn save(&mut self, claims: &Claims) -> Result<()>;
    /// Write the manifest.
    fn publish(&mut self) -> Result<()>;
}

struct Bus<'a, G> {
    session: &'a Session,
    slug: &'a str,
    chat: &'a str,
    at: u64,
    files: &'a [Capture],
    manifest: std::path::PathBuf,
    bytes: Vec<u8>,
    row: Vec<u8>,
    guard: &'a mut G,
}

impl<G: FnMut() -> Result<()>> Output for Bus<'_, G> {
    fn check(&mut self) -> Result<()> {
        (self.guard)()
    }
    fn published(&self) -> Option<String> {
        manifest_sha(&self.bytes)
    }
    fn prepare(&mut self, file: usize) -> Result<()> {
        let row = self.files[file].record(self.session, self.slug, self.chat, self.at)?;
        self.row = encode(&row)?;
        Ok(())
    }
    fn append(&mut self, _: &str) -> Result<String> {
        self.bytes.append(&mut self.row);
        if self.bytes.len() > 8 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        manifest_sha(&self.bytes).ok_or(Error::Invalid)
    }
    fn save(&mut self, claims: &Claims) -> Result<()> {
        claims.save(self.session, self.guard)
    }
    fn publish(&mut self) -> Result<()> {
        self.session
            .put(&self.manifest, &self.bytes, false, self.guard)
    }
}

pub(crate) fn capture(
    session: &Session,
    slug: &str,
    chat: &str,
    at: u64,
    limits: &Limits,
    files: &[Capture],
    guard: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    limits.check(files, at)?;
    let listed: Vec<_> = files
        .iter()
        .map(|file| file.listed(slug, chat))
        .collect::<Result<_>>()?;
    let mut claims = Claims::load(session)?;
    let manifest = session.bus().join("media/captured.jsonl");
    let mut bus = Bus {
        session,
        slug,
        chat,
        at,
        files,
        bytes: session.output(&manifest)?.unwrap_or_default(),
        manifest,
        row: Vec::new(),
        guard,
    };
    advance(&mut claims, slug, at, &listed, &mut bus)
}

/// The steps of one room. The gate accepts only what they can write, so every
/// change of the ledger belongs here.
fn advance(
    claims: &mut Claims,
    slug: &str,
    at: u64,
    files: &[Listed],
    out: &mut impl Output,
) -> Result<()> {
    let observed = out.published();
    if observed != claims.manifest_sha {
        // Only the exact write pinned before a crash can advance the ledger.
        if observed.is_none() || claims.publishing.as_ref().map(|(_, sha)| sha) != observed.as_ref()
        {
            return Err(Error::Conflict);
        }
        claims.commit_row()?;
        out.save(claims)?;
    } else if claims.publishing.take().is_some() {
        // No row reached the bus. Keep the original claim for confirmation.
        out.save(claims)?;
    }
    if claims
        .pending
        .values()
        .any(|p| p.slug == slug && p.stopped_at == Some(at))
    {
        return Ok(());
    }
    for (n, file) in files.iter().enumerate() {
        out.check()?;
        let (key, proof) = (&file.key, &file.proof);
        if let Some(saved) = claims.completed.get(key) {
            if saved != proof {
                return Err(Error::Conflict);
            }
            out.prepare(n)?;
            continue;
        }
        let existing = claims.pending.get(key);
        if existing.is_some_and(|p| p.slug != slug || p.proof != *proof) {
            return Err(Error::Conflict);
        }
        if !file.confirm && claims.pending.values().any(|p| p.slug == slug) {
            continue;
        }
        let known = existing.is_some();
        out.prepare(n)?;
        if !known {
            if file.confirm {
                return Err(Error::Conflict);
            }
            claims.pending.insert(
                key.clone(),
                Pending {
                    slug: slug.into(),
                    proof: proof.clone(),
                    stopped_at: (!file.confirmed).then_some(at),
                },
            );
            out.save(claims)?;
            if !file.confirmed {
                return Ok(());
            }
            out.check()?;
        } else if !file.confirmed {
            claims
                .pending
                .get_mut(key)
                .ok_or(Error::Checkpoint)?
                .stopped_at = Some(at);
            return out.save(claims);
        }
        claims.publishing = Some((key.clone(), out.append(key)?));
        out.save(claims)?;
        out.publish()?;
        claims.commit_row()?;
        out.save(claims)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, fs};

    const AT: u64 = 1768013101000;
    fn fixture() -> (tempfile::TempDir, Session, Capture) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("local")).unwrap();
        fs::create_dir(root.join("bus")).unwrap();
        fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
        let session = Session::acquire(&root).unwrap();
        initialize(&session, &mut || Ok(())).unwrap();
        let id = format!("sha256:{}", "a".repeat(64));
        let sent = "2026-01-10T11:40:00+09:00";
        let envelope = json!({"schema":"kakao-msg/v1","message":{
            "room_slug":"alpha","chat":"Fixture A","id":id,"sent_at":sent,"sender":"fixture",
            "attachments":[{"type":"file","name":"sample.txt","path":null}]}});
        session
            .put(
                &session
                    .bus()
                    .join("messages/alpha/2026-01-10/114000-aaaaaaaa.json"),
                &encode(&envelope).unwrap(),
                true,
                &mut || Ok(()),
            )
            .unwrap();
        let file = serde_json::from_value(json!({
            "operation":"save","outcome":"confirmed","name":"sample.txt","message_id":id,
            "sent_at":sent,"content":"abc","size_bytes":3,"sha256":format!("{:x}",Sha256::digest(b"abc"))
        })).unwrap();
        (dir, session, file)
    }

    fn apply(session: &Session, at: u64, file: &Capture) -> Result<()> {
        capture(
            session,
            "alpha",
            "Fixture A",
            at,
            &Limits::default(),
            std::slice::from_ref(file),
            &mut || Ok(()),
        )
    }

    #[test]
    fn relay_file_batch_distinguishes_occurrences_but_rejects_duplicate_and_foreign_rows() {
        let (_tmp, session, file) = fixture();
        let mut later = file.clone();
        later.sent_at = "2026-01-10T11:41:00+09:00".into();
        let limits = Limits::default();
        limits.check(&[file.clone(), later], AT).unwrap();
        assert_eq!(
            limits.check(&[file.clone(), file.clone()], AT),
            Err(Error::Invalid)
        );
        apply(&session, AT, &file).unwrap();
        let mut changed = file.clone();
        changed.content = Some("xyz".into());
        changed.sha256 = format!("{:x}", Sha256::digest(b"xyz"));
        assert_eq!(apply(&session, AT + 1, &changed), Err(Error::Conflict));
        let path = session.bus().join("media/captured.jsonl");
        let original = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(apply(&session, AT + 2, &file), Err(Error::Conflict));
        let extra = original.replace("alpha", "other");
        fs::write(&path, format!("{original}{extra}")).unwrap();
        assert_eq!(apply(&session, AT + 2, &file), Err(Error::Conflict));
    }

    #[test]
    fn relay_pending_room_blocks_new_saves_until_verified() {
        let (_tmp, session, mut file) = fixture();
        let root = session.local().parent().unwrap().to_owned();
        let mut held = file.clone();
        held.content = None;
        held.outcome = SaveOutcome::Timeout;
        apply(&session, AT, &held).unwrap();
        drop(session);
        let session = Session::acquire(&root).unwrap();
        let mut second = file.clone();
        second.message_id = format!("sha256:{}", "b".repeat(64));
        second.name = "second.txt".into();
        for slug in ["alpha", "beta"] {
            let envelope = json!({"schema":"kakao-msg/v1","message":{
                "room_slug":slug,"chat":"Fixture A","id":second.message_id,"sent_at":second.sent_at,"sender":"fixture",
                "attachments":[{"type":"file","name":second.name,"path":null}]}});
            session
                .put(
                    &session
                        .bus()
                        .join(format!("messages/{slug}/2026-01-10/114000-bbbbbbbb.json")),
                    &encode(&envelope).unwrap(),
                    true,
                    &mut || Ok(()),
                )
                .unwrap();
        }
        let manifest = session.bus().join("media/captured.jsonl");
        assert!(!manifest.exists());
        capture(
            &session,
            "beta",
            "Fixture A",
            AT,
            &Limits::default(),
            std::slice::from_ref(&second),
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&manifest).unwrap().lines().count(), 1);
        file.operation = Operation::Confirm;
        apply(&session, AT, &file).unwrap();
        assert_eq!(pending(&session).unwrap(), 1);
        apply(&session, AT + 1, &second).unwrap();
        assert_eq!(fs::read_to_string(&manifest).unwrap().lines().count(), 1);
        apply(&session, AT + 2, &file).unwrap();
        apply(&session, AT + 3, &second).unwrap();
        assert_eq!(fs::read_to_string(&manifest).unwrap().lines().count(), 3);
    }

    #[test]
    fn relay_uncertain_save_survives_restart_and_requires_separate_proof() {
        for outcome in [
            SaveOutcome::Timeout,
            SaveOutcome::Incomplete,
            SaveOutcome::FocusLost,
            SaveOutcome::Protected,
            SaveOutcome::Uncertain,
        ] {
            let (_dir, session, mut file) = fixture();
            let root = session.local().parent().unwrap().to_owned();
            let mut held = file.clone();
            held.outcome = outcome;
            held.content = None;
            apply(&session, AT, &held).unwrap();
            drop(session);
            let session = Session::acquire(&root).unwrap();
            let mut changed = file.clone();
            changed.sha256 = format!("{:x}", Sha256::digest(b"xyz"));
            changed.content = Some("xyz".into());
            assert_eq!(apply(&session, AT + 1, &changed), Err(Error::Conflict));
            apply(&session, AT + 1, &file).unwrap();
            let path = session.bus().join("media/captured.jsonl");
            assert!(!path.exists());
            assert_eq!(pending(&session).unwrap(), 1);
            file.operation = Operation::Confirm;
            apply(&session, AT + 2, &file).unwrap();
            apply(&session, AT + 3, &file).unwrap();
            assert_eq!(pending(&session).unwrap(), 0);
            let text = fs::read_to_string(path).unwrap();
            assert_eq!(text.lines().count(), 1);
            let record: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(record["message_id"], file.message_id);
            assert!(record.get("content").is_none());
        }
    }

    #[test]
    fn relay_restart_at_claim_and_manifest_boundaries_never_repeats_input() {
        for published in [false, true] {
            let (_dir, session, mut file) = fixture();
            let root = session.local().parent().unwrap().to_owned();
            let manifest = session.bus().join("media/captured.jsonl");
            let mut interrupt = || {
                if pending(&session)? == 1 && manifest.exists() == published {
                    return Err(Error::Expired);
                }
                Ok(())
            };
            assert_eq!(
                capture(
                    &session,
                    "alpha",
                    "Fixture A",
                    AT,
                    &Limits::default(),
                    std::slice::from_ref(&file),
                    &mut interrupt
                ),
                Err(Error::Expired)
            );
            drop(session);
            let session = Session::acquire(&root).unwrap();
            apply(&session, AT, &file).unwrap();
            assert_eq!(manifest.exists(), published);
            if !published {
                assert_eq!(pending(&session).unwrap(), 1);
                file.operation = Operation::Confirm;
                apply(&session, AT + 1, &file).unwrap();
            }
            assert_eq!(pending(&session).unwrap(), 0);
            assert_eq!(fs::read_to_string(manifest).unwrap().lines().count(), 1);
        }
    }

    /// The gate sees the ledger only between runs. A run that starts with one
    /// announced row can end with the row of another room.
    #[test]
    fn relay_can_withdraw_one_row_and_announce_another_in_one_run() {
        let (_dir, session, alpha) = fixture();
        let mut beta = alpha.clone();
        beta.message_id = format!("sha256:{}", "b".repeat(64));
        let envelope = json!({"schema":"kakao-msg/v1","message":{
            "room_slug":"beta","chat":"Fixture B","id":beta.message_id,"sent_at":beta.sent_at,
            "sender":"fixture","attachments":[{"type":"file","name":"sample.txt","path":null}]}});
        let path = "messages/beta/2026-01-10/114000-bbbbbbbb.json";
        session
            .put(
                &session.bus().join(path),
                &encode(&envelope).unwrap(),
                true,
                &mut || Ok(()),
            )
            .unwrap();
        let rooms = [("alpha", "Fixture A", &alpha), ("beta", "Fixture B", &beta)];
        let batch = rooms
            .iter()
            .map(|(slug, chat, file)| (slug.to_string(), vec![file.listed(slug, chat).unwrap()]))
            .collect::<Vec<_>>();
        let ledger = || export(&fs::read(session.local().join("file-claims.json")).unwrap());
        // The batch goes through its rooms until the row of `stop` is announced.
        let run = |stop: &str| {
            let key = rooms.iter().find(|r| r.0 == stop).unwrap();
            let key = key.2.claim(key.0, key.1).unwrap().0;
            let mut started = false;
            let result = rooms.iter().try_for_each(|(slug, chat, file)| {
                capture(
                    &session,
                    slug,
                    chat,
                    AT,
                    &Limits::default(),
                    std::slice::from_ref(file),
                    &mut || {
                        let now = ledger()?;
                        started |= now["publishing"].is_null();
                        if started && now["publishing"][0] == json!(key) {
                            return Err(Error::Expired);
                        }
                        Ok(())
                    },
                )
            });
            assert_eq!(result, Err(Error::Expired));
            let now = ledger().unwrap();
            assert_eq!(now["publishing"][0], json!(key));
            now
        };
        let (before, after) = (run("alpha"), run("beta"));
        assert_eq!(before["manifest_sha"], after["manifest_sha"]);
        assert_eq!(after["pending"].as_object().unwrap().len(), 2);
        assert!(!session.bus().join("media/captured.jsonl").exists());
        assert!(only_moved_by(&batch, AT, Some(&before), Some(&after)));
        inspect_pinned(Some(&after), b"").unwrap();
    }

    /// Ledger and manifest on disk.
    type Disk = (Vec<u8>, Option<Vec<u8>>);

    /// `only_moved_by` accepts exactly the ledgers that `capture` can leave
    /// behind for a batch, from every ledger it can start with.
    #[test]
    fn relay_gate_accepts_exactly_what_capture_can_write() {
        let next = AT + 60_000;
        let names = ["alpha", "beta", "gamma"];
        let chats = ["Fixture A", "Fixture B", "Fixture C"];
        // Room, message, Confirm, confirmed. Messages 1 of alpha and beta
        // are open from an earlier batch.
        type Plan = &'static [(usize, char, bool, bool)];
        let plans: [Plan; 4] = [
            &[
                (0, '1', true, true),
                (0, '2', false, true),
                (1, '1', true, true),
                (2, '3', false, true),
                (2, '4', false, true),
            ],
            &[
                (0, '2', false, true),
                (1, '1', true, false),
                (1, '2', false, true),
                (2, '3', false, true),
                (2, '4', false, false),
            ],
            &[
                (0, '1', false, true),
                (1, '1', true, true),
                (1, '2', false, false),
                (2, '3', false, false),
            ],
            // The gate must not depend on the order of the rooms.
            &[
                (2, '3', false, true),
                (1, '1', true, true),
                (1, '2', false, true),
                (0, '1', true, true),
            ],
        ];
        let (mut accepted, mut refused) = (0, 0);
        for plan in plans {
            let (_dir, session, base) = fixture();
            let file = |room: usize, id: char, confirm: bool, confirmed: bool| {
                let mut file = base.clone();
                file.message_id = format!("sha256:{}", id.to_string().repeat(64));
                file.name = format!("{id}.txt");
                if confirm {
                    file.operation = Operation::Confirm;
                }
                if !confirmed {
                    file.outcome = SaveOutcome::Timeout;
                    file.content = None;
                }
                let envelope = json!({"schema":"kakao-msg/v1","message":{
                    "room_slug":names[room],"chat":chats[room],"id":file.message_id,
                    "sent_at":file.sent_at,"sender":"fixture",
                    "attachments":[{"type":"file","name":file.name,"path":null}]}});
                let path = format!(
                    "messages/{}/2026-01-10/114000-{}.json",
                    names[room],
                    id.to_string().repeat(8)
                );
                session
                    .put(
                        &session.bus().join(path),
                        &encode(&envelope).unwrap(),
                        true,
                        &mut || Ok(()),
                    )
                    .unwrap();
                file
            };
            let write = |room: usize, at, files: &[Capture], guard: &mut dyn FnMut()| {
                let limits = Limits::default();
                let mut check = || {
                    guard();
                    Ok(())
                };
                capture(
                    &session,
                    names[room],
                    chats[room],
                    at,
                    &limits,
                    files,
                    &mut check,
                )
                .unwrap();
            };
            for room in [0, 1] {
                write(room, AT, &[file(room, '1', false, false)], &mut || {});
            }
            let mut rooms: Vec<(usize, Vec<Capture>)> = Vec::new();
            for &(room, id, confirm, confirmed) in plan {
                if rooms.last().is_none_or(|(last, _)| *last != room) {
                    rooms.push((room, Vec::new()));
                }
                let files = &mut rooms.last_mut().unwrap().1;
                files.push(file(room, id, confirm, confirmed));
            }
            let batch: Vec<(String, Vec<Listed>)> = rooms
                .iter()
                .map(|(room, files)| {
                    let listed = |file: &Capture| file.listed(names[*room], chats[*room]).unwrap();
                    (names[*room].to_owned(), files.iter().map(listed).collect())
                })
                .collect();

            // Every state on disk at any check, and where a rerun leads.
            let ledger = session.local().join("file-claims.json");
            let manifest = session.bus().join("media/captured.jsonl");
            let disk = || -> Disk { (fs::read(&ledger).unwrap(), fs::read(&manifest).ok()) };
            let mut states = vec![disk()];
            let mut leads: Vec<BTreeSet<usize>> = Vec::new();
            while leads.len() < states.len() {
                let start = states[leads.len()].clone();
                fs::write(&ledger, &start.0).unwrap();
                match &start.1 {
                    Some(bytes) => fs::write(&manifest, bytes).unwrap(),
                    None => drop(fs::remove_file(&manifest)),
                }
                let mut seen = vec![start];
                for (room, files) in &rooms {
                    write(*room, next, files, &mut || seen.push(disk()));
                    seen.push(disk());
                }
                let mut to = BTreeSet::new();
                for state in seen {
                    let known = states.iter().position(|s| *s == state);
                    to.insert(known.unwrap_or_else(|| {
                        states.push(state);
                        states.len() - 1
                    }));
                }
                leads.push(to);
            }
            loop {
                let more: Vec<BTreeSet<usize>> = leads
                    .iter()
                    .map(|to| to.iter().flat_map(|n| leads[*n].clone()).collect())
                    .collect();
                if more == leads {
                    break;
                }
                leads = more;
            }
            let ledgers: Vec<Value> = states.iter().map(|s| export(&s.0).unwrap()).collect();

            // Change every field of every ledger in every way.
            let mut keys: BTreeMap<String, (String, String)> = BTreeMap::new();
            for (slug, files) in &batch {
                for file in files {
                    keys.insert(file.key.clone(), (slug.clone(), file.proof.clone()));
                }
            }
            for (key, save) in ledgers[0]["pending"].as_object().unwrap() {
                let text = |name: &str| save[name].as_str().unwrap().to_owned();
                keys.insert(key.clone(), (text("slug"), text("proof")));
            }
            keys.insert("f".repeat(64), ("alpha".into(), "e".repeat(64)));
            let mut shas = HashSet::from([json!("c".repeat(64)), Value::Null]);
            for value in &ledgers {
                shas.insert(value["manifest_sha"].clone());
                shas.insert(value["publishing"][1].clone());
            }
            let mut found: HashSet<Value> = ledgers.iter().cloned().collect();
            for value in &ledgers {
                for (key, (slug, proof)) in &keys {
                    let mut change = |open: Option<Value>, done: Option<&str>| {
                        let mut value = value.clone();
                        for (list, new) in [("pending", open), ("completed", done.map(Value::from))]
                        {
                            let list = value[list].as_object_mut().unwrap();
                            list.remove(key);
                            if let Some(new) = new {
                                list.insert(key.clone(), new);
                            }
                        }
                        found.insert(value);
                    };
                    change(None, None);
                    change(None, Some(proof));
                    change(None, Some("other"));
                    for stopped in [None, Some(AT), Some(next), Some(next + 1)] {
                        let other = if slug == "beta" { "alpha" } else { "beta" };
                        for (slug, proof) in [
                            (slug.as_str(), proof.as_str()),
                            (other, proof),
                            (slug, "other"),
                        ] {
                            let open = json!({"slug":slug,"proof":proof,"stopped_at":stopped});
                            change(Some(open.clone()), None);
                            change(Some(open), Some(proof));
                        }
                    }
                }
                for sha in &shas {
                    let mut other = value.clone();
                    other["manifest_sha"] = sha.clone();
                    found.insert(other);
                    for key in keys.keys().filter(|_| !sha.is_null()) {
                        let mut other = value.clone();
                        other["publishing"] = json!([key, sha]);
                        found.insert(other);
                    }
                }
                let mut other = value.clone();
                other["publishing"] = Value::Null;
                found.insert(other);
            }

            for (n, before) in ledgers.iter().enumerate() {
                // The same ledger can be there with and without its row.
                let reached: Vec<&Value> = (0..ledgers.len())
                    .filter(|m| ledgers[*m] == ledgers[n])
                    .flat_map(|m| leads[m].iter().map(|to| &ledgers[*to]))
                    .collect();
                for after in &found {
                    let moved = only_moved_by(&batch, next, Some(before), Some(after));
                    if reached.contains(&after) {
                        assert!(moved, "refused: {before}\n{after}");
                        accepted += 1;
                    } else if moved {
                        // Only a hash that the first ledger does not hold is
                        // unknown to the gate. The rest must be reachable.
                        let shape = |value: &Value| {
                            let known = [&before["manifest_sha"], &before["publishing"][1]];
                            let hide = |sha: &Value| {
                                let new = !sha.is_null() && !known.contains(&sha);
                                if new { json!("new") } else { sha.clone() }
                            };
                            let mut other = value.clone();
                            // A row always changes the hash.
                            other["same"] = json!(value["publishing"][1] == value["manifest_sha"]);
                            other["manifest_sha"] = hide(&value["manifest_sha"]);
                            if !value["publishing"].is_null() {
                                other["publishing"][1] = hide(&value["publishing"][1]);
                            }
                            other
                        };
                        let mut like = (0..ledgers.len()).filter(|m| {
                            reached.contains(&&ledgers[*m]) && shape(&ledgers[*m]) == shape(after)
                        });
                        let first = like.next();
                        assert!(first.is_some(), "accepted: {before}\n{after}");
                        // The manifest shows a wrong hash. Only that of a row
                        // which is not there stays open, and a run drops it.
                        for m in first.into_iter().chain(like) {
                            let rows = states[m].1.as_deref().unwrap_or_default();
                            if inspect_pinned(Some(after), rows).is_ok() {
                                assert_eq!(after["manifest_sha"], json!(manifest_sha(rows)));
                                assert!(!after["publishing"].is_null());
                            }
                        }
                    } else {
                        refused += 1;
                    }
                }
            }
        }
        assert!(accepted > 100 && refused > 10_000, "{accepted} {refused}");
    }

    #[test]
    fn relay_refuses_unbound_or_oversized_save_before_claiming() {
        let (_dir, session, mut file) = fixture();
        let limits = Limits {
            max_bytes: 2,
            ..Limits::default()
        };
        assert_eq!(
            capture(
                &session,
                "alpha",
                "Fixture A",
                AT,
                &limits,
                std::slice::from_ref(&file),
                &mut || Ok(())
            ),
            Err(Error::Invalid)
        );
        file.operation = Operation::Confirm;
        assert_eq!(apply(&session, AT, &file), Err(Error::Conflict));
        file.operation = Operation::Save;
        file.content = Some("bad".to_owned());
        assert_eq!(apply(&session, AT, &file), Err(Error::Invalid));
        file.content = Some("abc".to_owned());
        file.message_id.pop();
        file.message_id.push('b');
        assert_eq!(apply(&session, AT, &file), Err(Error::MessageIdentity));
        assert_eq!(pending(&session).unwrap(), 0);
    }
}
