//! All destinations come from the relay, never the driver. Messages are
//! immutable. Heartbeats and the local checkpoint are replaceable.
use crate::{Error, Result, Session};
use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use serde::{
    Deserialize, Serialize,
    de::{Deserializer, MapAccess, Visitor, value::MapAccessDeserializer},
};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Write},
    marker::PhantomData,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) const LIMIT: u64 = 8 * 1024 * 1024;

/// A struct that the file writes as an object. Without this, a list with the
/// values in the right order would pass for one.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Object<T>(pub(crate) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        struct Only<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Only<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        from.deserialize_map(Only(PhantomData))
    }
}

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

fn read_bytes(file: File, len: u64) -> Result<Option<Vec<u8>>> {
    if len > LIMIT {
        return Err(Error::Invalid);
    }
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 != len {
        return Err(Error::Conflict);
    }
    Ok(Some(data))
}

fn isolation(err: Errno) -> Error {
    match err {
        Errno::LOOP | Errno::NOTDIR => Error::Isolation,
        Errno::EXIST => Error::Conflict,
        _ => Error::Storage,
    }
}

/// A file without any link is one that a new file replaced during the call. It
/// had this name alone, and whoever opens the name checks what is there then.
fn plain(stat: &fs::Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile && stat.st_nlink <= 1
}

/// Whether a plain file has this name. Anything else there is refused.
pub(crate) fn regular(dir: &File, name: &OsStr) -> Result<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if plain(&stat) => Ok(true),
        Ok(_) => Err(Error::Isolation),
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(isolation(e)),
    }
}

pub(crate) fn open_file(dir: &File, name: &OsStr) -> Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    unlinked(|| {
        let file = fs::openat(dir, name, flags, Mode::empty()).map_err(isolation)?;
        Ok(File::from(file))
    })
}

/// A reader without the lock can open a file right before a new one takes its
/// name. The old one then has no link at all, so the name is opened again.
fn unlinked(mut open: impl FnMut() -> Result<File>) -> Result<File> {
    for _ in 0..8 {
        let file = open()?;
        let meta = file.metadata()?;
        match meta.nlink() {
            1 if meta.is_file() => return Ok(file),
            0 if meta.is_file() => {}
            _ => break,
        }
    }
    Err(Error::Isolation)
}

pub(crate) fn same(a: &File, b: &File) -> Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

fn stage(dir: &File) -> Result<(String, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..128 {
        let name = format!(
            ".relay-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match fs::openat(dir, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => return Ok((name, File::from(fd))),
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(isolation(e)),
        }
    }
    Err(Error::Storage)
}

fn publish(dir: &File, temp: &str, name: &OsStr, immutable: bool) -> Result<()> {
    if !immutable {
        return fs::renameat(dir, temp, dir, name).map_err(isolation);
    }
    #[cfg(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        target_os = "redox"
    ))]
    {
        fs::renameat_with(dir, temp, dir, name, fs::RenameFlags::NOREPLACE).map_err(isolation)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        target_os = "redox"
    )))]
    {
        fs::linkat(dir, temp, dir, name, AtFlags::empty()).map_err(isolation)?;
        fs::unlinkat(dir, temp, AtFlags::empty()).map_err(isolation)
    }
}

// Match the portable reader's kakao-msg/v1 checks before relying on
// identity. Optional fields may be absent in older bus records.
fn readable(envelope: &serde_json::Value) -> bool {
    let msg = &envelope["message"];
    envelope["schema"] == "kakao-msg/v1"
        && envelope.get("provider").is_none_or(|v| v == "kakao")
        && envelope.get("kind").is_none_or(|v| v == "message")
        && msg["id"].as_str().is_some_and(|id| !id.trim().is_empty())
        && ["text", "sender", "reply_to"]
            .iter()
            .all(|k| msg.get(k).is_none_or(|v| v.is_null() || v.is_string()))
        && ["sent_at_estimated", "text_truncated", "is_me"]
            .iter()
            .all(|k| msg.get(k).is_none_or(serde_json::Value::is_boolean))
        && ["sent_at", "captured_at"].iter().all(|k| {
            msg.get(k).is_none_or(|v| {
                v.is_null()
                    || v.as_str()
                        .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
            })
        })
        && msg
            .get("attachments")
            .is_none_or(|v| v.is_null() || v.is_array())
}

/// Open a directory below an open one. Each lookup consumes exactly one
/// normal component and never follows a link.
pub(crate) fn descend(mut dir: File, path: &Path, create: bool) -> Result<Option<File>> {
    for part in path.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(Error::Isolation);
        };
        let open = || {
            fs::openat(
                &dir,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        };
        let fd = match open() {
            Ok(fd) => fd,
            Err(Errno::NOENT) if !create => return Ok(None),
            Err(Errno::NOENT) => {
                fs::mkdirat(&dir, name, Mode::RWXU).map_err(isolation)?;
                dir.sync_all()?;
                open().map_err(isolation)?
            }
            Err(e) => return Err(isolation(e)),
        };
        dir = File::from(fd);
    }
    Ok(Some(dir))
}

/// Sorted names in an open directory. Anything but a regular file is refused.
pub(crate) fn names(dir: &File) -> Result<Vec<String>> {
    match listing(dir)? {
        (names, None) => Ok(names),
        (_, Some(error)) => Err(error),
    }
}

/// Whether nothing at all has this name. Even a dangling link counts, and so
/// does an entry whose status cannot be read.
pub(crate) fn absent(dir: &File, name: &str) -> bool {
    matches!(
        fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

pub(crate) fn empty(dir: &File) -> Result<bool> {
    for entry in fs::Dir::read_from(dir).map_err(isolation)? {
        let entry = entry.map_err(isolation)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every name in an open directory, whatever it belongs to and whether or
/// not it is UTF-8.
pub(crate) fn entries(dir: &File) -> Result<Vec<OsString>> {
    let mut all = Vec::new();
    for entry in fs::Dir::read_from(dir).map_err(isolation)? {
        let entry = entry.map_err(isolation)?;
        all.push(OsStr::from_bytes(entry.file_name().to_bytes()).to_owned());
    }
    Ok(all)
}

/// The plain files, and the first error of an entry that is something else.
/// Only a failure that can be repeated ends the listing.
pub(crate) fn listing(dir: &File) -> Result<(Vec<String>, Option<Error>)> {
    let (mut names, mut odd) = (Vec::new(), None);
    for entry in fs::Dir::read_from(dir).map_err(isolation)? {
        let entry = entry.map_err(isolation)?;
        let Ok(name) = entry.file_name().to_str() else {
            odd = odd.or(Some(Error::Isolation));
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        match regular(dir, name.as_ref()) {
            Ok(true) => names.push(name.to_owned()),
            Ok(false) => {}
            Err(error @ (Error::Busy | Error::Storage)) => return Err(error),
            Err(error) => odd = odd.or(Some(error)),
        }
    }
    names.sort();
    Ok((names, odd))
}

pub(crate) fn fetch(dir: &File, name: &OsStr) -> Result<Option<Vec<u8>>> {
    if !regular(dir, name)? {
        return Ok(None);
    }
    let file = open_file(dir, name)?;
    let len = file.metadata()?.len();
    #[cfg(test)]
    watched(&SIZED, name);
    let bytes = read_bytes(file, len)?;
    #[cfg(test)]
    watched(&WATCH, name);
    Ok(bytes)
}

#[cfg(test)]
type Watch = Box<dyn FnMut(&OsStr)>;

#[cfg(test)]
thread_local! {
    /// Called after every read of a file, so that a test can count the reads
    /// or change a file between two of them.
    pub(crate) static WATCH: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) };
    /// Called between the look at the size of a file and its read.
    pub(crate) static SIZED: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) };
    /// Called after a file was put, installed, renamed or discarded under its
    /// name, so that a test can see what a crash between two changes leaves.
    pub(crate) static CHANGED: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn watched(key: &'static std::thread::LocalKey<std::cell::RefCell<Option<Watch>>>, name: &OsStr) {
    let Some(mut watch) = key.take() else {
        return;
    };
    watch(name);
    key.set(Some(watch));
}

/// Replace one file in an open directory through an exclusive staging file.
pub(crate) fn place(dir: &File, name: &str, bytes: &[u8]) -> Result<()> {
    put(dir, name, bytes, false)?;
    dir.sync_all()?;
    Ok(())
}

/// Write a new file the same way. A file that is already there stays. After
/// an error the new file is gone, or the error is a conflict.
pub(crate) fn create(dir: &File, name: &str, bytes: &[u8]) -> Result<()> {
    settle(dir, name, bytes, File::sync_all)
}

fn settle(
    dir: &File,
    name: &str,
    bytes: &[u8],
    sync: impl Fn(&File) -> std::io::Result<()>,
) -> Result<()> {
    let file = put(dir, name, bytes, true)?;
    let Err(error) = sync(dir) else {
        return Ok(());
    };
    let ours = open_file(dir, name.as_ref()).and_then(|f| same(&file, &f));
    if ours == Ok(true) && fs::unlinkat(dir, name, AtFlags::empty()).is_ok() {
        let _ = sync(dir);
    }
    Err(if absent(dir, name) {
        error.into()
    } else {
        Error::Conflict
    })
}

pub(crate) fn put(dir: &File, name: &str, bytes: &[u8], immutable: bool) -> Result<File> {
    let (temp, mut file) = stage(dir)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        if !same(&file, &open_file(dir, temp.as_ref())?)? {
            return Err(Error::Isolation);
        }
        regular(dir, name.as_ref())?;
        publish(dir, &temp, name.as_ref(), immutable)
    })();
    if result.is_err()
        && open_file(dir, temp.as_ref())
            .and_then(|f| same(&file, &f))
            .unwrap_or(false)
    {
        let _ = fs::unlinkat(dir, temp.as_str(), AtFlags::empty());
    }
    result?;
    #[cfg(test)]
    watched(&CHANGED, name.as_ref());
    Ok(file)
}

/// Move one entry between open directories. The caller owns the target.
pub(crate) fn relocate(from: &File, to: &File, name: &str) -> Result<()> {
    fs::renameat(from, name, to, name).map_err(isolation)?;
    to.sync_all()?;
    from.sync_all()?;
    Ok(())
}

/// Move a file to another name in its directory, over what has that name.
#[cfg(any(test, feature = "live"))]
pub(crate) fn rename(dir: &File, name: &str, to: &str) -> Result<()> {
    fs::renameat(dir, name, dir, to).map_err(isolation)?;
    dir.sync_all()?;
    #[cfg(test)]
    watched(&CHANGED, name.as_ref());
    Ok(())
}

pub(crate) fn discard(dir: &File, name: &str) -> Result<()> {
    fs::unlinkat(dir, name, AtFlags::empty()).map_err(isolation)?;
    dir.sync_all()?;
    #[cfg(test)]
    watched(&CHANGED, name.as_ref());
    Ok(())
}

impl Session {
    // Start at the directory locked during acquisition.
    fn parent(&self, path: &Path, create: bool) -> Result<Option<File>> {
        let parent = path.parent().ok_or(Error::Isolation)?;
        let (base, lock) = if parent.starts_with(self.local()) {
            (self.local(), &self.locks[0].0)
        } else {
            (self.bus(), &self.locks[1].0)
        };
        let below = parent.strip_prefix(base).map_err(|_| Error::Isolation)?;
        descend(lock.try_clone()?, below, create)
    }

    pub(crate) fn check_output(&self, path: &Path) -> Result<()> {
        if let Some(dir) = self.parent(path, false)? {
            regular(&dir, path.file_name().ok_or(Error::Isolation)?)?;
        }
        Ok(())
    }

    pub(crate) fn output(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        let Some(dir) = self.parent(path, false)? else {
            return Ok(None);
        };
        fetch(&dir, path.file_name().ok_or(Error::Isolation)?)
    }

    /// The message at this place, if there is one. In a live root an error of
    /// the bus, or a file that changes under the read, stays what it is, so it
    /// does not pass for a bad message.
    pub(crate) fn existing_message(
        &self,
        path: &Path,
        envelope: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>> {
        let unreadable = |err| match err {
            Error::Isolation => err,
            Error::Storage | Error::Conflict if self.is_live() => err,
            _ => Error::UnreadableMessage,
        };
        let Some(bytes) = self.output(path).map_err(unreadable)? else {
            return Ok(None);
        };
        let prior: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::UnreadableMessage)?;
        if !readable(&prior) {
            return Err(Error::UnreadableMessage);
        }
        for field in ["id", "chat", "room_slug", "sent_at"] {
            if prior["message"][field] != envelope["message"][field] {
                return Err(Error::MessageIdentity);
            }
        }
        Ok(Some(prior))
    }

    /// The `message` of every readable file in the room that has one of these
    /// IDs, on any day. Anything else in the folders is no evidence. But in a
    /// live root a visible entry that is no folder with a date as its name, or a
    /// matching name that is no plain file or changes under the read, ends the
    /// lookup.
    // ponytail: lists every day folder again for each message with a pipe whose
    // old ID is remembered. Index them once per scan if that gets slow.
    pub(crate) fn stored_messages(
        &self,
        slug: &str,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>> {
        let fatal = |err: &Error| match err {
            Error::Busy | Error::Storage => true,
            Error::Isolation | Error::Conflict => self.is_live(),
            _ => false,
        };
        let room = self.bus().join("messages").join(slug).join("day");
        let Some(room) = self.parent(&room, false)? else {
            return Ok(Vec::new());
        };
        let dated = |day: &str| {
            let date = day.parse::<chrono::NaiveDate>();
            // A year outside of 0 to 9999 has a sign.
            day.len() == 10 && date.is_ok_and(|date| date.to_string() == day)
        };
        let mut found = Vec::new();
        for day in entries(&room)? {
            if day.as_bytes().starts_with(b".") {
                continue;
            }
            // A replay passes over a name that is no UTF-8.
            let day = match day.to_str() {
                Some(day) if !self.is_live() || dated(day) => day,
                None if !self.is_live() => continue,
                _ => return Err(Error::Isolation),
            };
            let dir = match descend(room.try_clone()?, day.as_ref(), false) {
                Ok(Some(dir)) => dir,
                Err(err) if fatal(&err) => return Err(err),
                _ => continue,
            };
            for name in entries(&dir)?.iter().filter_map(|name| name.to_str()) {
                if !ids
                    .iter()
                    .any(|id| name.ends_with(&format!("-{}.json", &id[..8])))
                {
                    continue;
                }
                let bytes = match fetch(&dir, name.as_ref()) {
                    Err(err) if fatal(&err) => return Err(err),
                    bytes => bytes.unwrap_or_default(),
                };
                let Some(mut file) = bytes
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .filter(readable)
                else {
                    continue;
                };
                let id = file["message"]["id"].as_str();
                if id
                    .and_then(|id| id.strip_prefix("sha256:"))
                    .is_some_and(|id| ids.iter().any(|known| known == id))
                {
                    found.push(file["message"].take());
                }
            }
        }
        Ok(found)
    }

    pub(crate) fn put(
        &self,
        path: &Path,
        bytes: &[u8],
        immutable: bool,
        guard: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        guard()?;
        self.verify_binding()?;
        if let Some(existing) = self.output(path)? {
            if existing == bytes {
                return Ok(());
            }
            if immutable {
                return Err(Error::Conflict);
            }
        }
        self.install(path, bytes, immutable, || {
            guard()?;
            self.verify_binding()
        })
    }

    pub(crate) fn install(
        &self,
        path: &Path,
        bytes: &[u8],
        immutable: bool,
        guard: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let dir = self.parent(path, true)?.ok_or(Error::Isolation)?;
        self.install_at(dir, path, bytes, immutable, guard)
    }

    fn install_at(
        &self,
        dir: File,
        path: &Path,
        bytes: &[u8],
        immutable: bool,
        guard: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let name = path.file_name().ok_or(Error::Isolation)?;
        let (tmp, mut file) = stage(&dir)?;
        let temp = tmp.as_str();
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            guard()?;
            let current = self.parent(path, false)?.ok_or(Error::Isolation)?;
            if !same(&dir, &current)? || !same(&file, &open_file(&dir, temp.as_ref())?)? {
                return Err(Error::Isolation);
            }
            regular(&dir, name)?;
            publish(&dir, temp, name, immutable)?;
            Ok(())
        })();
        if result.is_err()
            && open_file(&dir, temp.as_ref())
                .and_then(|f| same(&file, &f))
                .unwrap_or(false)
        {
            let _ = fs::unlinkat(&dir, temp, AtFlags::empty());
        }
        result?;
        dir.sync_all()?;
        #[cfg(test)]
        watched(&CHANGED, name);
        Ok(())
    }
}

#[test]
fn staging_uses_the_open_directory_even_if_its_name_changes() {
    use std::{fs, os::unix::fs::symlink};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    fs::create_dir(root.join("bus")).unwrap();
    fs::create_dir(root.join("local")).unwrap();
    fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
    let session = Session::acquire(&root).unwrap();
    let parent = session.bus().join("status");
    let path = parent.join("relay.json");
    let original = root.join("original");
    let other = tempfile::tempdir().unwrap();
    let dir = session.parent(&path, true).unwrap().unwrap();
    // Swap after opening the verified parent, before creating the temp file.
    fs::rename(&parent, &original).unwrap();
    symlink(other.path(), &parent).unwrap();
    let result = session.install_at(dir, &path, b"fixture", false, || {
        assert_eq!(fs::read_dir(&original).unwrap().count(), 1);
        assert!(fs::read_dir(other.path()).unwrap().next().is_none());
        session.verify_binding()
    });
    assert_eq!(result, Err(Error::Isolation));
    assert!(fs::read_dir(&original).unwrap().next().is_none());
    fs::remove_file(&parent).unwrap();
    fs::rename(original, parent).unwrap();
    session
        .put(&path, b"fixture", false, &mut || Ok(()))
        .unwrap();
    assert_eq!(fs::read(path).unwrap(), b"fixture");
    assert!(fs::read_dir(other.path()).unwrap().next().is_none());
}

#[test]
fn a_new_file_that_cannot_be_kept_is_taken_back() {
    use std::os::unix::fs::PermissionsExt;
    use std::{fs, io};
    let fixture = tempfile::tempdir().unwrap();
    let dir = File::open(fixture.path()).unwrap();
    let path = fixture.path().join("new.json");
    let failing = |_: &File| Err(io::Error::other("sync"));
    assert_eq!(settle(&dir, "new.json", b"1", failing), Err(Error::Storage));
    assert!(fs::read_dir(fixture.path()).unwrap().next().is_none());
    // Nothing is in the way of a second try.
    create(&dir, "new.json", b"2").unwrap();
    assert_eq!(create(&dir, "new.json", b"3"), Err(Error::Conflict));
    assert_eq!(fs::read(&path).unwrap(), b"2");

    // Another file under the name stays, and the error says that it is there.
    fs::remove_file(&path).unwrap();
    let replaced = |_: &File| {
        fs::remove_file(&path)?;
        fs::write(&path, b"other")?;
        Err(io::Error::other("sync"))
    };
    assert_eq!(
        settle(&dir, "new.json", b"4", replaced),
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(&path).unwrap(), b"other");

    // The same is said of a file that cannot be taken back.
    fs::remove_file(&path).unwrap();
    let mode = |bits| fs::set_permissions(fixture.path(), fs::Permissions::from_mode(bits));
    let closed = |_: &File| {
        mode(0o500)?;
        Err(io::Error::other("sync"))
    };
    let result = settle(&dir, "new.json", b"5", closed);
    mode(0o700).unwrap();
    // Root ignores the mode, so there the file is gone.
    assert_eq!(result == Err(Error::Conflict), path.exists());
    assert!(result.is_err());
}

#[test]
fn a_file_that_was_just_replaced_stays_a_regular_file() {
    use std::fs;
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("state.json");
    fs::write(&path, "").unwrap();
    let dir = File::open(fixture.path()).unwrap();
    let stat = |name: &str| rustix::fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW).unwrap();
    // No link is what the call can see right when another file takes the name.
    for (links, expected) in [(0, true), (1, true), (2, false)] {
        let mut seen = stat("state.json");
        seen.st_nlink = links;
        assert_eq!(plain(&seen), expected, "{links}");
        let mut folder = stat(".");
        folder.st_nlink = links;
        assert!(!plain(&folder), "{links}");
    }
    let seen = || regular(&dir, "state.json".as_ref());
    assert_eq!(seen(), Ok(true));
    fs::hard_link(&path, fixture.path().join("link")).unwrap();
    assert_eq!(seen(), Err(Error::Isolation));
    fs::remove_file(&path).unwrap();
    assert_eq!(seen(), Ok(false));
}

#[test]
fn a_file_that_was_replaced_while_it_was_opened_is_opened_again() {
    use std::fs;
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("state.json");
    let replace = |left: &mut u32| {
        let file = File::open(&path)?;
        if *left > 0 {
            *left -= 1;
            fs::write(fixture.path().join("new"), left.to_string())?;
            fs::rename(fixture.path().join("new"), &path)?;
        }
        Ok(file)
    };
    fs::write(&path, "old").unwrap();
    let mut left = 2;
    let file = unlinked(|| replace(&mut left)).unwrap();
    assert_eq!(read_bytes(file, 1), Ok(Some(b"0".to_vec())));
    // One that never keeps its name is refused.
    let mut left = 99;
    let refused = unlinked(|| replace(&mut left));
    assert_eq!((refused.err(), left), (Some(Error::Isolation), 91));
    // So is a second name for the file, at once.
    fs::hard_link(&path, fixture.path().join("link")).unwrap();
    let mut left = 0;
    let refused = unlinked(|| replace(&mut left));
    assert_eq!(refused.err(), Some(Error::Isolation));
}
