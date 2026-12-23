//! All destinations come from the relay, never the driver. Messages are
//! immutable. Heartbeats and the local checkpoint are replaceable.
use crate::{Error, Result, Session, session::exact};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{ErrorKind, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

const LIMIT: u64 = 8 * 1024 * 1024;

pub(crate) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| Error::Invalid)?;
    bytes.push(b'\n');
    if bytes.len() > LIMIT as usize {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}

pub(crate) fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(encode(value)?)))
}

fn file_meta(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.nlink() == 1 => Ok(Some(m)),
        Ok(_) => Err(Error::Isolation),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Storage),
    }
}

pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(meta) = file_meta(path)? else {
        return Ok(None);
    };
    if meta.len() > LIMIT {
        return Err(Error::Invalid);
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if (opened.dev(), opened.ino(), opened.nlink()) != (meta.dev(), meta.ino(), 1) {
        return Err(Error::Isolation);
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 != meta.len() {
        return Err(Error::Conflict);
    }
    Ok(Some(data))
}

fn check_parent(base: &Path, parent: &Path, create: bool) -> Result<()> {
    let mut dir = base.to_path_buf();
    for part in parent
        .strip_prefix(base)
        .map_err(|_| Error::Isolation)?
        .components()
    {
        let std::path::Component::Normal(name) = part else {
            return Err(Error::Isolation);
        };
        let child = dir.join(name);
        match child.symlink_metadata() {
            Ok(m) if m.is_dir() => (),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if !create {
                    return Ok(());
                }
                fs::create_dir(&child)?;
                File::open(&dir)?.sync_all()?;
            }
            Ok(_) => return Err(Error::Isolation),
            Err(_) => return Err(Error::Storage),
        }
        dir = child;
    }
    Ok(())
}

impl Session {
    // Inspect without creating a directory or following an intermediate link.
    pub(crate) fn check_output(&self, path: &Path) -> Result<()> {
        let base = if path.starts_with(self.local()) {
            self.local()
        } else {
            self.bus()
        };
        check_parent(base, path.parent().ok_or(Error::Isolation)?, false)?;
        file_meta(path)?;
        Ok(())
    }

    pub(crate) fn existing_message(
        &self,
        path: &Path,
        envelope: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>> {
        let unreadable = |err| match err {
            Error::Isolation => err,
            _ => Error::UnreadableMessage,
        };
        self.check_output(path).map_err(unreadable)?;
        let Some(bytes) = read(path).map_err(unreadable)? else {
            return Ok(None);
        };
        let prior: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::UnreadableMessage)?;
        if !prior["message"].is_object() {
            return Err(Error::UnreadableMessage);
        }
        for field in ["id", "chat", "room_slug", "sent_at"] {
            if prior["message"][field] != envelope["message"][field] {
                return Err(Error::MessageIdentity);
            }
        }
        Ok(Some(prior))
    }

    pub(crate) fn put(
        &self,
        path: &Path,
        bytes: &[u8],
        immutable: bool,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        self.verify_binding()?;
        guard()?;
        let base = if path.starts_with(self.local()) {
            self.local()
        } else {
            self.bus()
        };
        let parent = path.parent().ok_or(Error::Isolation)?;
        check_parent(base, parent, true)?;
        if file_meta(path)?.is_some() {
            if exact(path, bytes)? {
                return Ok(());
            }
            if immutable {
                return Err(Error::Conflict);
            }
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        self.verify_binding()?;
        check_parent(base, parent, true)?;
        file_meta(path)?;
        guard()?;
        if immutable {
            temp.persist_noclobber(path)
                .map_err(|e| match e.error.kind() {
                    ErrorKind::AlreadyExists => Error::Conflict,
                    _ => Error::Storage,
                })?;
        } else {
            temp.persist(path).map_err(|_| Error::Storage)?;
        }
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}
