//! Export the immutable release payload. Host registration belongs to Suite.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/skills.rs"));

fn names() -> impl Iterator<Item = &'static str> {
    FILES
        .iter()
        .filter_map(|(name, _)| name.strip_suffix("/SKILL.md"))
}

pub(super) fn manifest() -> Value {
    json!(
        names()
            .map(|name| format!("skills/{name}"))
            .collect::<Vec<_>>()
    )
}

pub(super) fn list() -> Value {
    let skills: Vec<_> = names()
        .map(|name| {
            let mut hash = Sha256::new();
            let mut files = 0;
            // Sorted skill-relative names and bytes, separated by NUL.
            for &(key, bytes) in FILES {
                if let Some((owner, file)) = key.split_once('/')
                    && owner == name
                {
                    hash.update(file);
                    hash.update([0]);
                    hash.update(bytes);
                    hash.update([0]);
                    files += 1;
                }
            }
            json!({"name":name, "files":files, "sha256":format!("{:x}",hash.finalize())})
        })
        .collect();
    json!({"ok":true, "reason":"ok", "message":"Bundled skills.",
        "next":"achan skills export <dir>", "version":env!("CARGO_PKG_VERSION"),
        "truncated":false, "skills":skills})
}

pub(super) fn export(dir: &Path) -> Value {
    export_payload(dir, FILES, || {
        let mut result = list();
        result["message"] = json!("Exported skills.");
        result["next"] = json!("Inspect the exported files before linking through Agent Suite.");
        result
    })
}

pub(super) type Payload = &'static [(&'static str, &'static [u8])];

pub(super) fn export_payload(dir: &Path, files: Payload, report: impl FnOnce() -> Value) -> Value {
    #[cfg(unix)]
    match write_tree(dir, files) {
        Ok(()) => report(),
        Err(error) => {
            let reason = match error.kind() {
                std::io::ErrorKind::AlreadyExists => "export_conflict",
                std::io::ErrorKind::InvalidInput => "unsafe_destination",
                _ => "export_unavailable",
            };
            json!({"ok":false, "reason":reason,
                "message":"Cannot export to a linked, conflicting, managed or unwritable destination.",
                "next":"Choose a fresh writable directory outside agent skill folders."})
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, files, report);
        json!({"ok":false, "reason":"unsupported_platform", "message":"Secure export needs Unix.",
            "next":"Use a macOS or Linux release."})
    }
}

#[cfg(unix)]
fn write_tree(dir: &Path, files: Payload) -> std::io::Result<()> {
    use rustix::{
        fs::{self, Mode, OFlags},
        io::Errno,
    };
    use std::{
        fs::File,
        io::{ErrorKind, Read, Result, Write},
        os::unix::fs::MetadataExt,
        path::Component,
    };

    fn executable(key: &str) -> bool {
        key.ends_with(".sh") && key.starts_with("achan-")
    }
    // Pin every directory, including the user-supplied ancestors. A renamed
    // or replaced link must never redirect a later open or create.
    fn descend(root: &File, path: &Path, create: bool) -> Result<Option<File>> {
        let mut dir = root.try_clone()?;
        for part in path.components() {
            let Component::Normal(name) = part else {
                return Err(ErrorKind::InvalidInput.into());
            };
            let open = || {
                fs::openat(
                    &dir,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
            };
            let next = match open() {
                Ok(fd) => fd,
                Err(Errno::NOENT) if !create => return Ok(None),
                Err(Errno::NOENT) => {
                    fs::mkdirat(&dir, name, Mode::RWXU)?;
                    open()?
                }
                Err(Errno::LOOP | Errno::NOTDIR) => return Err(ErrorKind::InvalidInput.into()),
                Err(e) => return Err(e.into()),
            };
            dir = File::from(next);
        }
        Ok(Some(dir))
    }

    // Check existing contents before publishing any file. An unexpected
    // script or link inside a skill makes the whole export unsafe to use.
    fn inspect(dir: &File, prefix: &str, files: Payload) -> Result<usize> {
        let mut count = 0;
        for entry in fs::Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .to_str()
                .map_err(|_| ErrorKind::InvalidInput)?;
            if name == "." || name == ".." {
                continue;
            }
            let key = format!("{prefix}/{name}");
            if let Some((_, expected)) = files.iter().find(|(file, _)| *file == key) {
                let file = File::from(fs::openat(
                    dir,
                    name,
                    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                    Mode::empty(),
                )?);
                let meta = file.metadata()?;
                let mut bytes = Vec::new();
                if !meta.is_file()
                    || meta.nlink() != 1
                    || meta.len() != expected.len() as u64
                    || (executable(&key) && meta.mode() & 0o100 == 0)
                    || (!executable(&key) && meta.mode() & 0o111 != 0)
                {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                file.take(meta.len() + 1).read_to_end(&mut bytes)?;
                if bytes != *expected {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                count += 1;
            } else if files
                .iter()
                .any(|(file, _)| Path::new(file).starts_with(&key))
            {
                let child = descend(dir, Path::new(name), false)?.ok_or(ErrorKind::NotFound)?;
                count += inspect(&child, &key, files)?;
            } else {
                return Err(ErrorKind::AlreadyExists.into());
            }
        }
        Ok(count)
    }

    if dir.as_os_str().is_empty() || dir.components().any(|c| c == Component::ParentDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let absolute = std::env::current_dir()?.join(dir);
    if absolute.ancestors().any(|p| {
        p.file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("skills"))
            && p.parent().is_some_and(|parent| {
                parent
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    || parent.ancestors().any(|a| a.ends_with(".config"))
                    || std::env::var_os("CODEX_HOME").is_some_and(|home| Path::new(&home) == parent)
            })
    }) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let roots = files
        .iter()
        .map(|(name, _)| name.split_once('/').unwrap().0)
        .collect::<std::collections::BTreeSet<_>>();
    let root = descend(&File::open("/")?, absolute.strip_prefix("/").unwrap(), true)?
        .ok_or(ErrorKind::NotFound)?;
    for name in &roots {
        if let Some(skill) = descend(&root, Path::new(name), false)? {
            inspect(&skill, name, files)?;
        }
    }
    for &(key, bytes) in files {
        let path = Path::new(key);
        let parent = descend(&root, path.parent().unwrap(), true)?.ok_or(ErrorKind::NotFound)?;
        let mode = if executable(key) {
            Mode::RWXU
        } else {
            Mode::RUSR | Mode::WUSR
        };
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        match fs::openat(&parent, path.file_name().unwrap(), flags, mode) {
            Ok(fd) => {
                let mut file = File::from(fd);
                file.write_all(bytes)?;
                file.sync_all()?;
            }
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let mut verified = 0;
    for name in &roots {
        let skill = descend(&root, Path::new(name), false)?.ok_or(ErrorKind::NotFound)?;
        verified += inspect(&skill, name, files)?;
    }
    if verified != files.len() {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(())
}
