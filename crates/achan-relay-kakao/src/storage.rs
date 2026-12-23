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

fn ensure_parent(base: &Path, parent: &Path) -> Result<()> {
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
    // Identical bytes belong to this tick (including a resumed publication).
    // Compare against the original preview if expansion arrived later.
    pub(crate) fn put_message(
        &self,
        path: &Path,
        event: &crate::messages::Event,
        expansions: Option<&std::collections::BTreeSet<String>>,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<bool> {
        let envelope = &event.envelope;
        match self.put(path, &encode(envelope)?, true, guard) {
            Ok(()) => return Ok(true),
            Err(Error::Conflict) => (),
            Err(e) => return Err(e),
        }
        self.verify_binding()?;
        ensure_parent(self.bus(), path.parent().ok_or(Error::Isolation)?)?;
        let bytes = read(path)?.ok_or(Error::Conflict)?;
        let prior: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::Conflict)?;
        let time = |value: &serde_json::Value| {
            crate::bus::timestamp(value.as_str().ok_or(Error::Conflict)?)
                .map_err(|_| Error::Conflict)
        };
        let first = &prior["message"]["captured_at"];
        let captured = time(first)?;
        if captured < time(&envelope["message"]["sent_at"])?
            || captured >= time(&envelope["message"]["captured_at"])?
        {
            return Err(Error::Conflict);
        }
        let mut expected = envelope.clone();
        expected["message"]["captured_at"] = first.clone();
        let estimated = prior["message"]["sent_at_estimated"]
            .as_bool()
            .ok_or(Error::Conflict)?;
        expected["message"]["sent_at_estimated"] = estimated.into();
        if prior["message"]["text_truncated"] == true
            && let Some(preview) = &event.expanded_from
        {
            expected["message"]["text"] = preview.clone().into();
            expected["message"]["text_truncated"] = true.into();
        } else if expected["message"]["text_truncated"] == true
            && prior["message"].get("text_truncated").is_none()
        {
            // The preview-based ID alone cannot distinguish a genuine
            // expansion from arbitrary replacement text.
            let proof = digest(&(&expected["message"]["text"], &prior))?;
            if !expansions.is_some_and(|saved| saved.contains(&proof)) {
                return Err(Error::Conflict);
            }
            expected["message"]
                .as_object_mut()
                .ok_or(Error::Conflict)?
                .remove("text_truncated");
            expected["message"]["text"] = prior["message"]["text"].clone();
        }
        if encode(&expected)? != bytes {
            return Err(Error::Conflict);
        }
        Ok(false)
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
        ensure_parent(base, parent)?;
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
        ensure_parent(base, parent)?;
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
