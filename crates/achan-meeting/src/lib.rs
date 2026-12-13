//! Offline source review. Only metadata crosses the CLI boundary.
mod model;
mod review;

use achan_core::Workspace;
use chrono::Utc;
use model::{Draft, Example, Session, Source, Version};
pub use model::{Metadata, SourceInfo, Suggestion};
pub use review::{Context, Decision, Review};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, tempdir_in};
use uuid::Uuid;

pub const MAX_BYTES: usize = 2 * 1024 * 1024;
const SESSIONS: &str = ".maru/meetings/source-reviews";

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Input,
    Limit,
    Conflict,
    Original,
    HumanOnly,
    Unreviewed,
    /// A suggestion request is malformed or does not fit the session. The
    /// stored session is unaffected.
    Request,
    /// The workspace root or its configuration cannot be opened.
    Workspace,
    /// The writer lock cannot be taken.
    Lock,
    /// A new state or checkpoint file was not published. Nothing changed.
    Publish,
    /// The update was published but syncing its directory failed. It may be
    /// visible now and lost after a crash. Reload before any retry.
    Durability,
    Io,
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Error::Io
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
pub enum Kind {
    Note,
    Transcript,
}

/// Result of a tolerant scan. Unreadable sessions are only counted, never
/// named, because their directory names and contents are untrusted.
#[derive(Default, Serialize)]
pub struct Listing {
    pub sessions: Vec<Metadata>,
    pub unreadable: usize,
}

pub struct Store {
    root: PathBuf,
    workspace: Workspace,
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn new_id() -> String {
    Uuid::new_v4().to_string()
}
fn now() -> String {
    Utc::now().to_rfc3339()
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(|_| Error::Invalid)
}
fn safe_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 100
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    if !path.is_file() {
        return Err(Error::Invalid);
    }
    serde_json::from_slice(&fs::read(path)?).map_err(|_| Error::Invalid)
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize, create: bool) -> Result<()> {
    publish(path, &encode(value)?, create, sync_dir)
}

/// Failures before the atomic rename are `Publish`: the target is untouched.
/// A failure syncing the directory afterwards is `Durability`: the new bytes
/// may already be visible, so callers must reload instead of assuming either.
fn publish(
    path: &Path,
    bytes: &[u8],
    create: bool,
    sync: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<()> {
    let parent = path.parent().ok_or(Error::Invalid)?;
    let stage = || -> std::io::Result<NamedTempFile> {
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        Ok(tmp)
    };
    let tmp = stage().map_err(|_| Error::Publish)?;
    if create {
        tmp.persist_noclobber(path)
    } else {
        tmp.persist(path)
    }
    .map_err(|_| Error::Publish)?;
    sync(parent).map_err(|_| Error::Durability)
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.canonicalize().map_err(|_| Error::Workspace)?;
        let workspace = Workspace::load(&root).map_err(|_| Error::Workspace)?;
        Ok(Self { root, workspace })
    }

    // All interpolated components are validated IDs. Check managed descendants
    // of the resolved workspace, including dangling symlinks at the leaf.
    fn checked(&self, relative: impl AsRef<Path>) -> Result<PathBuf> {
        let path = self.root.join(relative);
        for part in path.ancestors().take_while(|p| *p != self.root) {
            match part.symlink_metadata() {
                Ok(meta) if meta.is_symlink() => return Err(Error::Invalid),
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(path)
    }

    fn lock(&self) -> Result<File> {
        self.workspace.lock().map_err(|_| Error::Lock)
    }

    pub fn import(&self, input: impl Read, kind: Kind) -> Result<Metadata> {
        self.create(input, kind, "stdin".into(), None)
    }

    pub fn import_file(&self, path: &Path, kind: Kind) -> Result<Metadata> {
        let path = self
            .root
            .join(path)
            .canonicalize()
            .map_err(|_| Error::Input)?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !path.starts_with(&self.root)
            || !path.is_file()
            || !matches!(ext.as_str(), "txt" | "md" | "markdown")
        {
            return Err(Error::Input);
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Input)?
            .to_owned();
        self.create(
            File::open(&path)?,
            kind,
            name,
            Some(path.to_string_lossy().into_owned()),
        )
    }

    fn create(
        &self,
        input: impl Read,
        kind: Kind,
        name: String,
        original_path: Option<String>,
    ) -> Result<Metadata> {
        let mut bytes = Vec::new();
        input.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Limit);
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::Input)?;
        if text.trim().is_empty() {
            return Err(Error::Input);
        }

        let _lock = self.lock()?;
        let root = self.checked(SESSIONS)?;
        fs::create_dir_all(&root)?;
        let id = new_id();
        let timestamp = now();
        let source = Source {
            id: new_id(),
            name,
            kind: match kind {
                Kind::Note => "note",
                Kind::Transcript => "transcript",
            }
            .into(),
            original_hash: hash(text.as_bytes()),
            original_text: text.clone(),
            text,
            imported_at: Some(timestamp.clone()),
            original_path,
            extra: Default::default(),
        };
        let parent = root.parent().ok_or(Error::Invalid)?;
        let staging = tempdir_in(parent).map_err(|_| Error::Publish)?;
        self.stage(staging.path(), &source).map_err(|e| match e {
            Error::Durability | Error::Io => Error::Publish,
            e => e,
        })?;
        let session = Session {
            id,
            revision: new_id(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
            draft: Draft {
                sources: vec![source],
                ..Default::default()
            },
            versions: vec![],
            confirmed_version_id: None,
            output_links: vec![],
            extra: Default::default(),
        };
        write_json(&staging.path().join("state.json"), &session, true).map_err(|e| match e {
            Error::Durability => Error::Publish,
            e => e,
        })?;
        fs::rename(staging.path(), root.join(&session.id)).map_err(|_| Error::Publish)?;
        sync_dir(&root).map_err(|_| Error::Durability)?;
        Ok(session.metadata())
    }

    fn stage(&self, dir: &Path, source: &Source) -> Result<()> {
        let originals = dir.join("originals");
        fs::create_dir(&originals)?;
        let mut file = File::create_new(originals.join(format!("{}.txt", source.id)))?;
        file.write_all(source.original_text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        sync_dir(&originals)?;
        Ok(())
    }

    fn verify(&self, id: &str, draft: &Draft) -> Result<()> {
        let mut ids = HashSet::new();
        if draft.sources.is_empty() {
            return Err(Error::Invalid);
        }
        for source in &draft.sources {
            safe_id(&source.id)?;
            if !ids.insert(&source.id)
                || !matches!(source.kind.as_str(), "note" | "transcript")
                || source.original_text.len() > MAX_BYTES
                || source.text.len() > MAX_BYTES
            {
                return Err(Error::Invalid);
            }
            let file = self.checked(format!("{SESSIONS}/{id}/originals/{}.txt", source.id))?;
            if !file.is_file()
                || fs::metadata(&file)?.len() != source.original_text.len() as u64
                || fs::read(file)? != source.original_text.as_bytes()
                || hash(source.original_text.as_bytes()) != source.original_hash
            {
                return Err(Error::Original);
            }
        }
        let mut people = HashSet::new();
        for person in &draft.participants {
            if !people.insert(&person.id)
                || !matches!(person.attendance.as_str(), "attendee" | "mentioned")
                || !matches!(person.status.as_str(), "confirmed" | "uncertain")
            {
                return Err(Error::Invalid);
            }
        }
        let mut seen = HashSet::new();
        for s in &draft.suggestions {
            if !seen.insert(&s.id)
                || !ids.contains(&s.source_id)
                || !matches!(
                    s.status.as_str(),
                    "pending" | "accepted" | "rejected" | "edited" | "uncertain"
                )
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    fn load(&self, id: &str) -> Result<Session> {
        safe_id(id)?;
        let session: Session = read_json(&self.checked(format!("{SESSIONS}/{id}/state.json"))?)?;
        if session.id != id {
            return Err(Error::Invalid);
        }
        safe_id(&session.revision)?;
        self.verify(id, &session.draft)?;
        Ok(session)
    }

    /// Publish under the lock only if the stored revision and every original
    /// hash still match what the caller loaded. This guards against a writer
    /// that bypassed the lock before this point, but it cannot serialize such
    /// a writer: one that publishes after this check can still be overwritten.
    fn save(&self, mut session: Session, expected: &str) -> Result<Metadata> {
        let current = self.load(&session.id)?;
        let originals = |s: &Session| {
            s.draft
                .sources
                .iter()
                .map(|x| (x.id.clone(), x.original_hash.clone()))
                .collect::<Vec<_>>()
        };
        if current.revision != expected || originals(&current) != originals(&session) {
            return Err(Error::Conflict);
        }
        session.revision = new_id();
        session.updated_at = now();
        let path = self.checked(format!("{SESSIONS}/{}/state.json", session.id))?;
        write_json(&path, &session, false)?;
        Ok(session.metadata())
    }

    pub fn show(&self, id: &str) -> Result<Metadata> {
        Ok(self.load(id)?.metadata())
    }

    pub fn path(&self, id: &str) -> Result<String> {
        self.load(id)?;
        Ok(format!("{SESSIONS}/{id}/state.json"))
    }

    /// Root failures fail the scan. A failing session is counted as
    /// unreadable so valid siblings stay visible. Direct reads stay strict.
    pub fn list(&self) -> Result<Listing> {
        let root = self.checked(SESSIONS)?;
        let mut list = Listing::default();
        if root.try_exists()? {
            if !root.is_dir() {
                return Err(Error::Invalid);
            }
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                let Ok(kind) = entry.file_type() else {
                    list.unreadable += 1;
                    continue;
                };
                if kind.is_file() {
                    continue;
                }
                match entry.file_name().to_str().map(|id| self.show(id)) {
                    Some(Ok(meta)) => list.sessions.push(meta),
                    _ => list.unreadable += 1,
                }
            }
        }
        list.sessions.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    pub fn examples(&self) -> Result<usize> {
        let path = self.checked(".maru/meetings/correction-examples.json")?;
        if !path.try_exists()? {
            return Ok(0);
        }
        let examples: Vec<Example> = read_json(&path)?;
        if examples.iter().any(|e| {
            e.before.trim().is_empty()
                || e.after.trim().is_empty()
                || e.reason.trim().is_empty()
                || !matches!(
                    e.scope["kind"].as_str(),
                    Some("general" | "person" | "institution" | "project")
                )
        }) {
            return Err(Error::Invalid);
        }
        Ok(examples.iter().filter(|e| e.enabled).count())
    }

    pub fn version(&self, id: &str, version_id: &str) -> Result<String> {
        safe_id(version_id)?;
        let session = self.load(id)?;
        let path = self.checked(format!("{SESSIONS}/{id}/revisions/{version_id}.json"))?;
        let v: Version = read_json(&path)?;
        if v.id != version_id
            || !session.versions.contains(&v)
            || v.content_hash != hash(&encode(&v.draft)?)
        {
            return Err(Error::Invalid);
        }
        self.verify(id, &v.draft)?;
        Ok(v.content_hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_session() -> (tempfile::TempDir, Store, Session) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("workspace.config.yaml"),
            include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
        )
        .unwrap();
        let store = Store::open(dir.path()).unwrap();
        let id = store.import(&b"SYNTHETIC note"[..], Kind::Note).unwrap().id;
        let session = store.load(&id).unwrap();
        (dir, store, session)
    }

    #[test]
    fn save_refuses_a_stale_expected_revision() {
        let (_dir, store, session) = store_with_session();
        let id = session.id.clone();
        let stored = store.load(&id).unwrap().revision;
        assert!(matches!(
            store.save(session, "stale-rev"),
            Err(Error::Conflict)
        ));
        assert_eq!(store.load(&id).unwrap().revision, stored);
    }

    #[test]
    fn save_refuses_changed_original_hashes() {
        let (_dir, store, mut session) = store_with_session();
        let id = session.id.clone();
        let expected = session.revision.clone();
        session.draft.sources[0].original_hash = hash(b"SYNTHETIC other");
        assert!(matches!(
            store.save(session, &expected),
            Err(Error::Conflict)
        ));
        assert_eq!(store.load(&id).unwrap().revision, expected);
    }

    #[test]
    fn failure_before_rename_is_publish_and_leaves_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, b"old").unwrap();
        assert_eq!(
            publish(&path, b"new", true, |_| Ok(())),
            Err(Error::Publish)
        );
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let missing = dir.path().join("absent/state.json");
        assert_eq!(
            publish(&missing, b"new", false, |_| Ok(())),
            Err(Error::Publish)
        );
    }

    #[test]
    fn sync_failure_after_rename_is_uncertain_durability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, b"old").unwrap();
        let failed = publish(&path, b"new", false, |_| Err(ErrorKind::Other.into()));
        assert_eq!(failed, Err(Error::Durability));
        // The replacement is already visible, so retrying blindly is unsafe.
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}
