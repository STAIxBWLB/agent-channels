//! Directory locks and device numbers are session-local. Persistent identity
//! must survive a remount without accepting a replacement at the same path.
use crate::{
    Error, Result,
    storage::{absent, descend, empty, fetch, open_file},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs::{File, Metadata, TryLockError},
    io::{ErrorKind, Read},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

const MARKER: &[u8] = b"achan-relay-fixture/v1\n";
const LIVE: &[u8] = b"achan-relay-live/v1\n";
const LEGACY: &str = "achan-relay-binding/v1";
const CURRENT: &str = "achan-relay-binding/v2";
type Identity = (u64, u64);

fn identity(meta: &Metadata) -> Identity {
    (meta.dev(), meta.ino())
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Persistent {
    location: String,
    inode: u64,
    birth: (u64, u32),
}

#[derive(PartialEq, Eq)]
struct Observation {
    runtime: [Identity; 3],
    persistent: [Persistent; 3],
}

fn birth(meta: &Metadata) -> Result<(u64, u32)> {
    let age = meta
        .created()
        .map_err(|_| Error::IdentityUnavailable)?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::IdentityUnavailable)?;
    if age.is_zero() || meta.ino() == 0 {
        return Err(Error::IdentityUnavailable);
    }
    Ok((age.as_secs(), age.subsec_nanos()))
}

fn directory(path: &Path, ancestor: bool) -> Result<Metadata> {
    let meta = path.symlink_metadata().map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => Error::MissingDirectory,
        _ => Error::Storage,
    })?;
    if meta.is_symlink() {
        return Err(if ancestor {
            Error::NonCanonical
        } else {
            Error::Isolation
        });
    }
    if !meta.is_dir() {
        return Err(Error::MissingDirectory);
    }
    Ok(meta)
}

fn observed_directory(path: &Path) -> Result<(Identity, Persistent)> {
    let meta = directory(path, false)?;
    let canonical = path.canonicalize()?;
    if canonical != path {
        return Err(Error::NonCanonical);
    }
    let persistent = Persistent {
        location: format!("{:x}", Sha256::digest(canonical.as_os_str().as_bytes())),
        inode: meta.ino(),
        birth: birth(&meta)?,
    };
    Ok((identity(&meta), persistent))
}

fn absolute(root: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(root)?;
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(Error::NonCanonical);
    }
    Ok(path.components().collect())
}

/// The directories of one relay. Their content is only read through these.
pub(crate) struct Opened {
    pub(crate) root: File,
    pub(crate) local: File,
    pub(crate) bus: File,
}

impl Opened {
    /// Open each directory once. The path must lead to them without a link.
    pub(crate) fn at(root: &Path) -> Result<Self> {
        Self::observed(&absolute(root)?).map(|(opened, _)| opened)
    }

    fn observed(root: &Path) -> Result<(Self, Observation)> {
        let ids = locate(root)?;
        let dir = File::open(root)?;
        let below = |name| {
            descend(dir.try_clone()?, Path::new(name), false)?.ok_or(Error::MissingDirectory)
        };
        let opened = Self {
            local: below("local")?,
            bus: below("bus")?,
            root: dir,
        };
        opened.is(&ids)?;
        Ok((opened, ids))
    }

    fn is(&self, ids: &Observation) -> Result<()> {
        for (dir, expected) in [&self.root, &self.local, &self.bus]
            .into_iter()
            .zip(&ids.runtime)
        {
            if identity(&dir.metadata()?) != *expected {
                return Err(Error::Binding);
            }
        }
        Ok(())
    }

    /// Whether the marker names a live root.
    pub(crate) fn marked(&self) -> Result<bool> {
        match fetch(&self.root, ".achan-relay".as_ref()) {
            Ok(Some(bytes)) if bytes == MARKER => Ok(false),
            Ok(Some(bytes)) if bytes == LIVE => Ok(true),
            Err(error @ (Error::Storage | Error::Isolation)) => Err(error),
            _ => Err(Error::Marker),
        }
    }

    // Even a dangling link or an unreadable status leaves ownership uncertain.
    fn vacant(&self) -> Result<()> {
        if absent(&self.local, "incumbent.running") {
            Ok(())
        } else {
            Err(Error::Incumbent)
        }
    }
}

/// Where the path leads now. This compares identities and reads no content.
fn locate(root: &Path) -> Result<Observation> {
    for parent in root
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        directory(parent, true)?;
    }
    let (a, first) = observed_directory(root)?;
    let (b, second) = observed_directory(&root.join("local"))?;
    let (c, third) = observed_directory(&root.join("bus"))?;
    if a == b || b == c || a == c {
        return Err(Error::IdentityUnavailable);
    }
    Ok(Observation {
        runtime: [a, b, c],
        persistent: [first, second, third],
    })
}

fn inspect(root: &Path) -> Result<(Opened, Observation, bool)> {
    let (opened, ids) = Opened::observed(root)?;
    let live = opened.marked()?;
    opened.vacant()?;
    Ok((opened, ids, live))
}

fn binding(ids: &[Persistent; 3]) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(ids).map_err(|_| Error::Storage)?;
    let checksum = format!("{:x}", Sha256::digest(bytes));
    serde_json::to_vec(&(CURRENT, ids, checksum)).map_err(|_| Error::Storage)
}

#[derive(PartialEq, Eq)]
enum Existing {
    Empty,
    Legacy(Identity),
    Current,
}

// A missing binding is only a fresh start if no previous publication is visible.
// In particular, runtime.json is a fixture input, not a commit record.
fn existing(dirs: &Opened, observed: &Observation) -> Result<Existing> {
    existing_or(dirs, observed, false)
}

// An explicit import may bind a bus that the old relay already filled. Local
// relay state without its binding stays lost evidence in both cases.
fn existing_or(dirs: &Opened, observed: &Observation, import: bool) -> Result<Existing> {
    let local = &dirs.local;
    if absent(local, "binding.json") {
        if [
            "dedupe.json",
            "snapshot.sha256",
            "pending.json",
            "progress.json",
            "file-claims.json",
        ]
        .iter()
        .any(|file| !absent(local, file))
            || !import && !empty(&dirs.bus)?
        {
            return Err(Error::Binding);
        }
        return Ok(Existing::Empty);
    }
    let file = open_file(local, "binding.json".as_ref())?;
    let opened = file.metadata()?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(Error::BindingCorrupt);
    }
    if let Ok((version, ids)) = serde_json::from_slice::<(String, [Identity; 3])>(&bytes) {
        let exact = serde_json::to_vec(&(LEGACY, ids)).map_err(|_| Error::Storage)?;
        if version != LEGACY || bytes != exact {
            return Err(Error::BindingCorrupt);
        }
        // A v1 device change is ambiguous. Never infer continuity, even if
        // inode numbers happen to agree after a replacement or remount.
        let written = birth(&opened)?;
        if ids != observed.runtime || observed.persistent.iter().any(|id| id.birth > written) {
            return Err(Error::Binding);
        }
        return Ok(Existing::Legacy(identity(&opened)));
    }
    let (version, ids, _): (String, [Persistent; 3], String) =
        serde_json::from_slice(&bytes).map_err(|_| Error::BindingCorrupt)?;
    if version != CURRENT || binding(&ids)? != bytes {
        return Err(Error::BindingCorrupt);
    }
    if ids != observed.persistent {
        return Err(Error::Binding);
    }
    Ok(Existing::Current)
}

/// A helper forked by another thread can hold a copy of the descriptor until
/// it execs. Closing ours would then keep the lock, so release it explicitly.
pub(crate) struct Lock(pub(crate) File);

impl Lock {
    pub(crate) fn acquire(dir: File) -> Result<Self> {
        dir.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Error::Busy,
            TryLockError::Error(_) => Error::Storage,
        })?;
        Ok(Self(dir))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn opened(root: &File, [local, bus]: &[Lock; 2]) -> Result<Opened> {
    Ok(Opened {
        root: root.try_clone()?,
        local: local.0.try_clone()?,
        bus: bus.0.try_clone()?,
    })
}

pub struct Session {
    root: PathBuf,
    local: PathBuf,
    bus: PathBuf,
    ids: Observation,
    /// The kind of root when the session began. It cannot change under it.
    live: bool,
    dir: File,
    /// The bytes of `progress.json` that this session relies on, or that it
    /// has none. Outside of a live command nothing is compared.
    progress: RefCell<Option<Option<Vec<u8>>>>,
    pub(crate) locks: [Lock; 2],
}

impl Session {
    /// Check an uninitialized copy or verify its existing evidence without
    /// taking ownership, creating a binding, or upgrading a v1 binding. The
    /// caller works on one kind of root, so the other one is refused.
    pub(crate) fn look(root: &Path, live: bool) -> Result<Opened> {
        let seen = || {
            let (dirs, ids, marked) = inspect(&absolute(root)?)?;
            if marked != live {
                return Err(if marked {
                    Error::LiveRoot
                } else {
                    Error::Marker
                });
            }
            existing(&dirs, &ids)?;
            Ok(dirs)
        };
        // A first run can bind the root between two of these reads. The binding
        // is there before anything else, so a second look finds it.
        match seen() {
            Err(Error::Binding) => seen(),
            seen => seen,
        }
    }

    /// Read-only prerequisites of an import. The old relay may still run. The
    /// path only has to lead to the directories the caller already opened. The
    /// caller has read the marker.
    pub(crate) fn inspect_import(root: &Path, dirs: &Opened) -> Result<()> {
        let ids = locate(&absolute(root)?)?;
        dirs.is(&ids)?;
        existing_or(dirs, &ids, true)?;
        Ok(())
    }

    /// Own a fixture root. Whoever starts here publishes recorded input, so a
    /// live root is refused.
    pub fn acquire(root: &Path) -> Result<Self> {
        Self::acquire_after(root, Self::recorded).map(|(session, ())| session)
    }

    pub(crate) fn is_live(&self) -> bool {
        self.live
    }

    pub(crate) fn recorded(&self) -> Result<()> {
        if self.live {
            return Err(Error::LiveRoot);
        }
        Ok(())
    }

    /// Continue under locks the caller already holds. They come back with an
    /// error, so a refused session never opens a gap. An import may bind a
    /// bus that the old relay filled. `live` is the kind of root the caller
    /// checked, so a marker that changed since then is refused.
    pub(crate) fn adopt(
        root: &Path,
        dir: &File,
        locks: [Lock; 2],
        import: bool,
        live: bool,
    ) -> std::result::Result<Self, (Error, [Lock; 2])> {
        let found = (|| {
            let (root, dir) = (absolute(root)?, dir.try_clone()?);
            let ids = locate(&root)?;
            let dirs = opened(&dir, &locks)?;
            dirs.is(&ids)?;
            dirs.vacant()?;
            Ok((root, ids, dir))
        })();
        let (root, ids, dir) = match found {
            Ok(found) => found,
            Err(e) => return Err((e, locks)),
        };
        let session = Self {
            local: root.join("local"),
            bus: root.join("bus"),
            root,
            ids,
            live,
            dir,
            progress: RefCell::default(),
            locks,
        };
        match session.bind(import, |_| Ok(())) {
            Ok(()) => Ok(session),
            Err(e) => Err((e, session.locks)),
        }
    }

    pub(crate) fn release(self) -> [Lock; 2] {
        self.locks
    }

    /// Finish the caller's startup checks under both locks before creating
    /// or upgrading a binding, so a refused start changes no relay state. This
    /// accepts both kinds of root, so a replay also needs `recorded`.
    pub(crate) fn acquire_after<T>(
        root: &Path,
        ready: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<(Self, T)> {
        let session = Self::lock(root)?;
        let value = session.bind(false, ready)?;
        Ok((session, value))
    }

    /// Own the root for as long as this lives, and write nothing. A new root
    /// stays unbound.
    #[cfg(any(test, feature = "live"))]
    pub(crate) fn held(root: &Path) -> Result<Self> {
        let session = Self::lock(root)?;
        session.check()?;
        Ok(session)
    }

    fn lock(root: &Path) -> Result<Self> {
        let root = absolute(root)?;
        let (dirs, ids, live) = inspect(&root)?;
        Ok(Self {
            local: root.join("local"),
            bus: root.join("bus"),
            root,
            ids,
            live,
            dir: dirs.root,
            progress: RefCell::default(),
            locks: [Lock::acquire(dirs.local)?, Lock::acquire(dirs.bus)?],
        })
    }

    /// From now on, refuse to save over a `progress.json` that this session
    /// did not write. Call it before the state is loaded, so that no change
    /// falls between the two.
    #[cfg(any(test, feature = "live"))]
    pub(crate) fn watch_progress(&self) -> Result<()> {
        let bytes = self.progress_bytes()?;
        self.progress.replace(Some(bytes));
        Ok(())
    }

    /// A file that is too large is no state that a relay saved.
    fn progress_bytes(&self) -> Result<Option<Vec<u8>>> {
        fetch(&self.opened()?.local, "progress.json".as_ref()).map_err(|error| match error {
            Error::Invalid => Error::Checkpoint,
            other => other,
        })
    }

    pub(crate) fn check_progress(&self) -> Result<()> {
        let known = self.progress.borrow();
        let Some(known) = known.as_ref() else {
            return Ok(());
        };
        if self.progress_bytes()? != *known {
            return Err(Error::Checkpoint);
        }
        Ok(())
    }

    pub(crate) fn saved_progress(&self, bytes: Vec<u8>) {
        if let Some(known) = self.progress.borrow_mut().as_mut() {
            *known = Some(bytes);
        }
    }

    fn bind<T>(&self, import: bool, ready: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let prior = self.check_or(import)?;
        let value = ready(self)?;
        if prior != Existing::Current {
            let file = self.local().join("binding.json");
            let bytes = binding(&self.ids.persistent)?;
            self.install(&file, &bytes, prior == Existing::Empty, || {
                if self.check_or(import)? != prior {
                    return Err(Error::Binding);
                }
                Ok(())
            })?;
        }
        self.verify_binding()?;
        Ok(value)
    }

    fn check(&self) -> Result<Existing> {
        self.check_or(false)
    }

    fn check_or(&self, import: bool) -> Result<Existing> {
        // The path is only compared. Everything is read from the directories
        // that were locked.
        if locate(&self.root)? != self.ids {
            return Err(Error::Binding);
        }
        let dirs = self.opened()?;
        if dirs.marked()? != self.live {
            return Err(Error::Marker);
        }
        dirs.vacant()?;
        existing_or(&dirs, &self.ids, import)
    }

    pub fn verify_binding(&self) -> Result<()> {
        if self.check()? == Existing::Current {
            Ok(())
        } else {
            Err(Error::Binding)
        }
    }

    /// Whether this session owns exactly these directories.
    pub(crate) fn owns(&self, dirs: &Opened) -> Result<()> {
        dirs.is(&self.ids)
    }

    pub(crate) fn opened(&self) -> Result<Opened> {
        opened(&self.dir, &self.locks)
    }

    pub(crate) fn bus(&self) -> &Path {
        &self.bus
    }

    pub(crate) fn local(&self) -> &Path {
        &self.local
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("local")).unwrap();
        fs::create_dir(root.join("bus")).unwrap();
        fs::write(root.join(".achan-relay"), MARKER).unwrap();
        (tmp, root)
    }

    fn refused(root: &Path, error: Error) {
        assert_eq!(Session::look(root, false).err(), Some(error));
        assert_eq!(Session::acquire(root).err(), Some(error));
    }

    #[test]
    fn remount_can_change_device_numbers_only_between_sessions() {
        let (_tmp, root) = fixture();
        let path = root.join("local/binding.json");
        let mut session = Session::acquire(&root).unwrap();
        let original = fs::read(&path).unwrap();
        let inode = path.metadata().unwrap().ino();
        assert!(Session::look(&root, false).is_ok());
        // Pretend the live session was opened before a device renumbering.
        // The old runtime view still agrees with the persistent document.
        for (device, _) in &mut session.ids.runtime {
            *device ^= 1;
        }
        assert!(matches!(
            existing(&session.opened().unwrap(), &session.ids),
            Ok(Existing::Current)
        ));
        assert_eq!(session.verify_binding(), Err(Error::Binding));
        drop(session);
        let fresh = Session::acquire(&root).unwrap();
        fresh.verify_binding().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(path.metadata().unwrap().ino(), inode);
    }

    #[test]
    fn only_the_exact_v1_binding_can_upgrade_under_both_locks() {
        let (_tmp, root) = fixture();
        let file = root.join("local/binding.json");
        let (_, ids, _) = inspect(&root).unwrap();
        let legacy = serde_json::to_vec(&("achan-relay-binding/v1", ids.runtime)).unwrap();
        fs::write(&file, &legacy).unwrap();
        let bus = Lock::acquire(File::open(root.join("bus")).unwrap()).unwrap();
        Session::look(&root, false).unwrap();
        assert_eq!(Session::acquire(&root).err(), Some(Error::Busy));
        assert_eq!(fs::read(&file).unwrap(), legacy);
        drop(bus);
        let mut wrong = ids.runtime;
        wrong[2].0 ^= 1;
        let different = serde_json::to_vec(&(LEGACY, wrong)).unwrap();
        fs::write(&file, &different).unwrap();
        refused(&root, Error::Binding);
        assert_eq!(fs::read(&file).unwrap(), different);
        let mut changed = legacy.clone();
        changed.push(b' ');
        fs::write(&file, &changed).unwrap();
        refused(&root, Error::BindingCorrupt);
        assert_eq!(fs::read(&file).unwrap(), changed);
        fs::write(&file, &legacy).unwrap();
        Session::acquire(&root).unwrap().verify_binding().unwrap();
        assert_eq!(fs::read(&file).unwrap(), binding(&ids.persistent).unwrap());
        Session::look(&root, false).unwrap();
    }

    #[test]
    fn a_missing_binding_never_adopts_existing_runtime_progress() {
        let (_tmp, root) = fixture();
        let local = root.join("local");
        let file = local.join("binding.json");
        fs::write(local.join("runtime.json"), b"{}").unwrap();
        Session::look(&root, false).unwrap();
        assert!(!file.exists());
        for name in [
            "progress.json",
            "pending.json",
            "dedupe.json",
            "snapshot.sha256",
        ] {
            let orphan = local.join(name);
            fs::write(&orphan, b"").unwrap();
            refused(&root, Error::Binding);
            assert!(!file.exists());
            fs::remove_file(orphan).unwrap();
        }
        fs::write(root.join("bus/unknown"), b"").unwrap();
        refused(&root, Error::Binding);
        fs::remove_file(root.join("bus/unknown")).unwrap();
        let session = Session::acquire(&root).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(session.verify_binding(), Err(Error::Binding));
        assert!(!file.exists());
    }

    #[test]
    fn linked_ancestors_and_leaf_links_are_distinguished_from_missing_directories() {
        let (_tmp, root) = fixture();
        // A private stand-in for macOS /tmp -> /private/tmp.
        let alias = root.join("tmp");
        symlink(root.parent().unwrap(), &alias).unwrap();
        refused(&alias.join(root.file_name().unwrap()), Error::NonCanonical);
        refused(&alias, Error::Isolation);
        fs::remove_dir(root.join("bus")).unwrap();
        refused(&root, Error::MissingDirectory);
        assert!(!root.join("local/binding.json").exists());
    }

    #[test]
    fn an_identical_inode_at_a_new_location_or_with_a_different_birth_is_not_rebound() {
        let (_tmp, root) = fixture();
        let mut ids = inspect(&root).unwrap().1.persistent;
        let file = root.join("local/binding.json");
        ids[2].birth.0 += 1;
        let different = binding(&ids).unwrap();
        fs::write(&file, &different).unwrap();
        refused(&root, Error::Binding);
        assert_eq!(fs::read(&file).unwrap(), different);
        fs::remove_file(&file).unwrap();
        drop(Session::acquire(&root).unwrap());
        let saved = fs::read(&file).unwrap();
        let target = tempfile::tempdir().unwrap();
        let moved = target.path().canonicalize().unwrap().join("moved");
        fs::rename(&root, &moved).unwrap();
        refused(&moved, Error::Binding);
        assert_eq!(fs::read(moved.join("local/binding.json")).unwrap(), saved);
    }

    #[test]
    fn session_locks_both_directories_and_releases_them_on_drop_or_failure() {
        let (_tmp, root) = fixture();
        let session = Session::acquire(&root).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Busy)));
        assert_eq!(fs::read_dir(session.bus()).unwrap().count(), 0);
        drop(session);
        let bus = Lock::acquire(File::open(root.join("bus")).unwrap()).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Busy)));
        drop(Lock::acquire(File::open(root.join("local")).unwrap()).unwrap());
        drop(bus);
        Session::acquire(&root).unwrap().verify_binding().unwrap();
    }

    #[test]
    fn replaced_bus_cannot_be_adopted_on_restart() {
        let (_tmp, root) = fixture();
        let session = Session::acquire(&root).unwrap();
        fs::rename(session.bus(), root.join("old")).unwrap();
        fs::create_dir(session.bus()).unwrap();
        assert!(matches!(session.verify_binding(), Err(Error::Binding)));
        drop(session);
        assert!(matches!(Session::acquire(&root), Err(Error::Binding)));
        fs::remove_dir(root.join("bus")).unwrap();
        symlink("old", root.join("bus")).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Isolation)));
    }

    #[test]
    fn binding_damage_never_triggers_repair() {
        let (_tmp, root) = fixture();
        let session = Session::acquire(&root).unwrap();
        let file = session.local().join("binding.json");
        let original = fs::read(&file).unwrap();
        fs::write(&file, b"{}").unwrap();
        assert_eq!(session.verify_binding(), Err(Error::BindingCorrupt));
        drop(session);
        let mut damaged: serde_json::Value = serde_json::from_slice(&original).unwrap();
        damaged[2] = serde_json::json!("0".repeat(64));
        for bytes in [
            b"{}".to_vec(),
            damaged.to_string().into_bytes(),
            vec![b'x'; 4097],
        ] {
            fs::write(&file, &bytes).unwrap();
            refused(&root, Error::BindingCorrupt);
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
        fs::remove_file(&file).unwrap();
        let copy = root.join("other");
        fs::write(&copy, &original).unwrap();
        symlink(&copy, &file).unwrap();
        refused(&root, Error::Isolation);
        fs::remove_file(&file).unwrap();
        fs::hard_link(&copy, &file).unwrap();
        refused(&root, Error::Isolation);
        assert_eq!(fs::read(copy).unwrap(), original);
    }

    #[test]
    fn marker_and_incumbent_checks_repeat_under_lock() {
        let (_tmp, root) = fixture();
        let running = root.join("local/incumbent.running");
        symlink("unknown", &running).unwrap();
        refused(&root, Error::Incumbent);
        fs::remove_file(&running).unwrap();
        let session = Session::acquire(&root).unwrap();
        fs::write(&running, b"").unwrap();
        assert!(matches!(session.verify_binding(), Err(Error::Incumbent)));
        fs::remove_file(running).unwrap();
        let marker = root.join(".achan-relay");
        fs::remove_file(&marker).unwrap();
        assert_eq!(session.verify_binding(), Err(Error::Marker));
        drop(session);
        refused(&root, Error::Marker);
        fs::write(&marker, b"bad").unwrap();
        refused(&root, Error::Marker);
        fs::remove_file(&marker).unwrap();
        fs::write(root.join("copy"), MARKER).unwrap();
        symlink("copy", marker).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Isolation)));
    }

    #[test]
    fn a_session_keeps_the_kind_of_root_it_began_with() {
        let (_tmp, root) = fixture();
        let marker = root.join(".achan-relay");
        fs::write(&marker, LIVE).unwrap();
        // Whoever publishes a recording is refused before a binding exists.
        refused(&root, Error::LiveRoot);
        assert!(!root.join("local/binding.json").exists());
        for (begun, other) in [(LIVE, MARKER), (MARKER, LIVE)] {
            fs::write(&marker, begun).unwrap();
            let (session, ()) = Session::acquire_after(&root, |_| Ok(())).unwrap();
            session.verify_binding().unwrap();
            fs::write(&marker, other).unwrap();
            assert_eq!(session.verify_binding(), Err(Error::Marker));
        }
    }
}
