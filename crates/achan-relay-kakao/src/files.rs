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

fn valid_hash(s: &str) -> bool {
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
    pub(crate) fn claim(&self, slug: &str, chat: &str) -> Result<(String, String)> {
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

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pending {
    slug: String,
    proof: String,
    stopped_at: Option<u64>,
}

#[derive(Serialize, Deserialize, Default)]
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
                Ok(claims)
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

/// No relay writes a ledger with a Save that is both open and confirmed.
fn parsed(claims: Option<&Value>) -> Result<Claims> {
    let claims = claims
        .map(|v| Claims::deserialize(v).map_err(|_| Error::Checkpoint))
        .transpose()?
        .unwrap_or_default();
    if claims
        .pending
        .keys()
        .any(|key| claims.completed.contains_key(key))
    {
        return Err(Error::Checkpoint);
    }
    Ok(claims)
}

/// Whether `capture` can have written `after` from `before` for one pinned
/// batch, whose files are given as key, slug and proof. The caller has
/// checked that no known Save is lost, reopened or has another proof.
pub(crate) fn only_moved_by(
    batch: &BTreeMap<String, (String, String)>,
    at: u64,
    before: Option<&Value>,
    after: Option<&Value>,
) -> bool {
    let (Ok(before), Ok(after)) = (parsed(before), parsed(after)) else {
        return false;
    };
    let pending = after.pending.iter().all(|(key, now)| {
        let known = before.pending.get(key);
        let stopped = now.stopped_at == Some(at) || known.is_none() && now.stopped_at.is_none();
        known == Some(now)
            || stopped
                && batch
                    .get(key)
                    .is_some_and(|(slug, proof)| (slug, proof) == (&now.slug, &now.proof))
    });
    let confirmed = |(key, proof): (&String, &String)| {
        before.completed.contains_key(key) || batch.get(key).is_some_and(|(_, p)| p == proof)
    };
    // One run can withdraw the row of one room and announce that of another.
    let announced = after
        .publishing
        .as_ref()
        .is_none_or(|(key, _)| batch.contains_key(key) && after.pending.contains_key(key));
    pending
        && after.completed.iter().all(confirmed)
        && (announced || after.publishing == before.publishing)
        // Only a confirmed row moves the manifest, and it always does.
        && (after.manifest_sha != before.manifest_sha)
            == (after.completed.len() > before.completed.len())
}

pub(crate) fn import(
    session: &Session,
    claims: &Value,
    guard: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    Claims::deserialize(claims)
        .map_err(|_| Error::Checkpoint)?
        .save(session, guard)
}

/// The exact bytes that import writes.
pub(crate) fn sealed(claims: &Value) -> Result<Vec<u8>> {
    let claims = Claims::deserialize(claims).map_err(|_| Error::Checkpoint)?;
    encode(&(digest(&claims)?, &claims))
}

/// Every Save by key, with its proof and whether it was confirmed.
pub(crate) fn saves(claims: &Value) -> Result<BTreeMap<String, (String, bool)>> {
    let claims = parsed(Some(claims))?;
    let done = claims.completed.into_iter().map(|(k, p)| (k, (p, true)));
    let open = claims.pending.into_iter();
    Ok(done
        .chain(open.map(|(k, p)| (k, (p.proof, false))))
        .collect())
}

/// The one written form, so equal ledgers compare equal.
pub(crate) fn normal(claims: &Value) -> Result<Value> {
    let claims = Claims::deserialize(claims).map_err(|_| Error::Checkpoint)?;
    Ok(json!(claims))
}

pub(crate) fn export(bytes: &[u8]) -> Result<Value> {
    let (checksum, claims): (String, Claims) =
        serde_json::from_slice(bytes).map_err(|_| Error::Checkpoint)?;
    if digest(&claims)? != checksum {
        return Err(Error::Checkpoint);
    }
    Ok(json!(claims))
}

pub(crate) fn pending(session: &Session) -> Result<usize> {
    Ok(Claims::load(session)?.pending.len())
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
    let mut claims = Claims::load(session)?;
    let manifest = session.bus().join("media/captured.jsonl");
    let mut bytes = session.output(&manifest)?.unwrap_or_default();
    let observed = manifest_sha(&bytes);
    if observed != claims.manifest_sha {
        // Only the exact write pinned before a crash can advance the ledger.
        if observed.is_none() || claims.publishing.as_ref().map(|(_, sha)| sha) != observed.as_ref()
        {
            return Err(Error::Conflict);
        }
        claims.commit_row()?;
        claims.save(session, guard)?;
    } else if claims.publishing.take().is_some() {
        // No row reached the bus. Keep the original claim for confirmation.
        claims.save(session, guard)?;
    }
    if claims
        .pending
        .values()
        .any(|p| p.slug == slug && p.stopped_at == Some(at))
    {
        return Ok(());
    }
    for file in files {
        guard()?;
        let (key, proof) = file.claim(slug, chat)?;
        if let Some(saved) = claims.completed.get(&key) {
            if saved != &proof {
                return Err(Error::Conflict);
            }
            file.record(session, slug, chat, at)?;
            continue;
        }
        let existing = claims.pending.get(&key);
        if existing.is_some_and(|p| p.slug != slug || p.proof != proof) {
            return Err(Error::Conflict);
        }
        if file.operation == Operation::Save && claims.pending.values().any(|p| p.slug == slug) {
            continue;
        }
        let row = file.record(session, slug, chat, at)?;
        if existing.is_none() {
            if file.operation == Operation::Confirm {
                return Err(Error::Conflict);
            }
            claims.pending.insert(
                key.clone(),
                Pending {
                    slug: slug.into(),
                    proof,
                    stopped_at: (file.outcome != SaveOutcome::Confirmed).then_some(at),
                },
            );
            claims.save(session, guard)?;
            if file.outcome != SaveOutcome::Confirmed {
                return Ok(());
            }
            guard()?;
        } else if file.outcome != SaveOutcome::Confirmed {
            claims
                .pending
                .get_mut(&key)
                .ok_or(Error::Checkpoint)?
                .stopped_at = Some(at);
            return claims.save(session, guard);
        }
        bytes.extend(encode(&row)?);
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        claims.publishing = Some((key, manifest_sha(&bytes).ok_or(Error::Invalid)?));
        claims.save(session, guard)?;
        session.put(&manifest, &bytes, false, guard)?;
        claims.commit_row()?;
        claims.save(session, guard)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
            .map(|(slug, chat, file)| {
                let (key, proof) = file.claim(slug, chat).unwrap();
                (key, (slug.to_string(), proof))
            })
            .collect();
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
