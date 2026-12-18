//! A marked synthetic copy stores only its local binding, with no lock files on the bus.
use crate::{Error, Result};
use std::{
    fs::{File, Metadata, TryLockError},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MARKER: &[u8] = b"achan-relay-fixture/v1\n";
type Identity = (u64, u64);

fn identity(meta: &Metadata) -> Identity {
    (meta.dev(), meta.ino())
}

fn directory(path: &Path) -> Result<Identity> {
    let meta = path.symlink_metadata().map_err(|_| Error::Isolation)?;
    if !meta.is_dir() {
        return Err(Error::Isolation);
    }
    Ok(identity(&meta))
}

pub(crate) fn exact(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() != expected.len() as u64 {
        return Ok(false);
    }
    let file = File::open(path)?;
    if identity(&meta) != identity(&file.metadata()?) {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    file.take(meta.len() + 1).read_to_end(&mut bytes)?;
    Ok(bytes == expected)
}

fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
}

fn inspect(root: &Path) -> Result<[Identity; 3]> {
    for parent in root
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        directory(parent)?;
    }
    let local = root.join("local");
    let ids = [
        directory(root)?,
        directory(&local)?,
        directory(&root.join("bus"))?,
    ];
    if !exact(&root.join(".achan-relay"), MARKER).unwrap_or(false) {
        return Err(Error::Isolation);
    }
    // Even a dangling link or an unreadable status leaves ownership uncertain.
    if !absent(&local.join("incumbent.running")) {
        return Err(Error::Incumbent);
    }
    Ok(ids)
}

fn lock(path: &Path, expected: Identity) -> Result<File> {
    let dir = File::open(path)?;
    if identity(&dir.metadata()?) != expected {
        return Err(Error::Binding);
    }
    dir.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => Error::Busy,
        TryLockError::Error(_) => Error::Storage,
    })?;
    Ok(dir)
}

pub struct Session {
    root: PathBuf,
    local: PathBuf,
    bus: PathBuf,
    ids: [Identity; 3],
    locks: [File; 2],
}

impl Session {
    pub fn acquire(root: &Path) -> Result<Self> {
        let root: PathBuf = std::path::absolute(root)?.components().collect();
        let ids = inspect(&root)?;
        let local = root.join("local");
        let bus = root.join("bus");
        let locks = [lock(&local, ids[1])?, lock(&bus, ids[2])?];
        let session = Self {
            root,
            local,
            bus,
            ids,
            locks,
        };
        let file = session.local().join("binding.json");
        if absent(&file) {
            if !absent(&session.local().join("dedupe.json"))
                || !absent(&session.local().join("snapshot.sha256"))
                || std::fs::read_dir(session.bus())?.next().is_some()
            {
                return Err(Error::Binding);
            }
            let bytes = session.binding()?;
            let mut tmp = tempfile::NamedTempFile::new_in(session.local())?;
            tmp.write_all(&bytes)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&file).map_err(|_| Error::Storage)?;
            session.locks[0].sync_all()?;
        }
        session.verify_binding()?;
        Ok(session)
    }

    fn binding(&self) -> Result<Vec<u8>> {
        if inspect(&self.root)? != self.ids {
            return Err(Error::Binding);
        }
        serde_json::to_vec(&("achan-relay-binding/v1", self.ids)).map_err(|_| Error::Storage)
    }

    pub fn verify_binding(&self) -> Result<()> {
        if exact(&self.local().join("binding.json"), &self.binding()?).unwrap_or(false) {
            Ok(())
        } else {
            Err(Error::Binding)
        }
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

    #[test]
    fn session_locks_both_directories_and_releases_them_on_drop_or_failure() {
        let (_tmp, root) = fixture();
        let session = Session::acquire(&root).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Busy)));
        assert_eq!(fs::read_dir(session.bus()).unwrap().count(), 0);
        drop(session);
        let bus = File::open(root.join("bus")).unwrap();
        bus.try_lock().unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Busy)));
        File::open(root.join("local")).unwrap().try_lock().unwrap();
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
        fs::write(&file, b"{}").unwrap();
        assert_eq!(session.verify_binding(), Err(Error::Binding));
        drop(session);
        assert!(matches!(Session::acquire(&root), Err(Error::Binding)));
        assert_eq!(fs::read(file).unwrap(), b"{}");
    }

    #[test]
    fn marker_and_incumbent_checks_repeat_under_lock() {
        let (_tmp, root) = fixture();
        let running = root.join("local/incumbent.running");
        symlink("unknown", &running).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Incumbent)));
        fs::remove_file(&running).unwrap();
        let session = Session::acquire(&root).unwrap();
        fs::write(&running, b"").unwrap();
        assert!(matches!(session.verify_binding(), Err(Error::Incumbent)));
        fs::remove_file(running).unwrap();
        let marker = root.join(".achan-relay");
        fs::remove_file(&marker).unwrap();
        assert!(matches!(session.verify_binding(), Err(Error::Isolation)));
        drop(session);
        assert!(matches!(Session::acquire(&root), Err(Error::Isolation)));
        fs::write(root.join("copy"), MARKER).unwrap();
        symlink("copy", marker).unwrap();
        assert!(matches!(Session::acquire(&root), Err(Error::Isolation)));
    }
}
