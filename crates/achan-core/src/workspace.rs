use crate::{Error, Ledger, Log, Manifest, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
struct Config {
    inbox: Inbox,
}

#[derive(Deserialize)]
struct Inbox {
    root: PathBuf,
    schema_version: Option<u32>,
    #[serde(default)]
    paths: Paths,
    #[serde(default)]
    naming: Naming,
    channels: HashMap<String, Channel>,
}

#[derive(Default, Deserialize)]
struct Paths {
    pending: Option<PathBuf>,
    state: Option<PathBuf>,
    receipts: Option<PathBuf>,
    cursors: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct Naming {
    manifest_file: Option<String>,
    raw_dir: Option<String>,
    item_id_template: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Channel {
    pub provider: String,
    pub kind: String,
    #[serde(default)]
    pub source_kinds: HashMap<String, String>,
    #[serde(default)]
    pub drop_paths: Vec<PathBuf>,
}

pub struct Workspace {
    pub(crate) workspace: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) pending: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) receipts: PathBuf,
    cursors: PathBuf,
    pub(crate) manifest: String,
    pub(crate) raw: String,
    pub(crate) template: String,
    pub(crate) channels: HashMap<String, Channel>,
}

#[derive(Serialize)]
pub struct Report {
    pub pending: usize,
    pub receipts: usize,
    pub cursors: usize,
}

pub(crate) fn single(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

// Reject links in output paths, including a dangling link at the leaf.
pub(crate) fn check_path(path: &Path) -> Result<()> {
    for part in path.ancestors() {
        match part.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return Err(Error::Config),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

fn log(path: &Path, kind: Log) -> Result<Ledger> {
    match fs::read(path) {
        Ok(bytes) => Ledger::parse(&bytes, kind),
        Err(e) if e.kind() == ErrorKind::NotFound => Ledger::parse(&[], kind),
        Err(e) => Err(e.into()),
    }
}

impl Workspace {
    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let bytes = fs::read(root.join("workspace.config.yaml")).map_err(|_| Error::Config)?;
        let Config { inbox } = serde_norway::from_slice(&bytes).map_err(|_| Error::Config)?;
        let dir = if let Ok(tail) = inbox.root.strip_prefix("~") {
            std::env::home_dir().ok_or(Error::Config)?.join(tail)
        } else {
            root.join(&inbox.root)
        };
        // A copied config must not redirect the writer to another workspace.
        if inbox.schema_version.is_some_and(|v| v != 1)
            || !dir.strip_prefix(&root).is_ok_and(relative)
            || inbox.channels.is_empty()
        {
            return Err(Error::Config);
        }

        let state = inbox.paths.state.unwrap_or_else(|| "_state".into());
        let pending = inbox
            .paths
            .pending
            .unwrap_or_else(|| "items/pending".into());
        let receipts = inbox
            .paths
            .receipts
            .unwrap_or_else(|| state.join("index.jsonl"));
        let cursors = inbox
            .paths
            .cursors
            .unwrap_or_else(|| state.join("sync-cursors.jsonl"));
        let manifest = inbox
            .naming
            .manifest_file
            .unwrap_or_else(|| "manifest.yaml".into());
        let raw = inbox.naming.raw_dir.unwrap_or_else(|| "raw".into());
        let template = inbox
            .naming
            .item_id_template
            .unwrap_or_else(|| "{date}-{channel}-{slug}".into());
        if [&state, &pending, &receipts, &cursors]
            .iter()
            .any(|p| !relative(p))
            || receipts.starts_with(&cursors)
            || cursors.starts_with(&receipts)
            || [&receipts, &cursors]
                .iter()
                .any(|p| p.starts_with(&pending) || pending.starts_with(p) || state.starts_with(p))
            || receipts == state.join("achan.lock")
            || cursors == state.join("achan.lock")
            || pending.starts_with(&state)
            || state.starts_with(&pending)
            || !single(&manifest)
            || !single(&raw)
            || manifest == raw
            || !single(&template)
        {
            return Err(Error::Config);
        }
        for file in [&pending, &state, &receipts, &cursors] {
            check_path(&dir.join(file))?;
        }
        Ok(Self {
            pending: dir.join(pending),
            state: dir.join(state),
            receipts: dir.join(receipts),
            cursors: dir.join(cursors),
            workspace: root,
            root: dir,
            manifest,
            raw,
            template,
            channels: inbox.channels,
        })
    }

    pub(crate) fn read(&self) -> Result<(Ledger, Ledger, Vec<Manifest>)> {
        let receipts = log(&self.receipts, Log::Receipts)?;
        let cursors = log(&self.cursors, Log::Cursors)?;
        let mut items = Vec::new();
        if self.pending.try_exists()? {
            for entry in fs::read_dir(&self.pending)? {
                let entry = entry?;
                let ty = entry.file_type()?;
                if ty.is_symlink() {
                    return Err(Error::Manifest);
                }
                if !ty.is_dir() {
                    continue;
                }
                let file = entry.path().join(&self.manifest);
                check_path(&file)?;
                let item = Manifest::parse(&fs::read(file).map_err(|_| Error::Manifest)?)?;
                if entry.file_name() != std::ffi::OsStr::new(item.field("id")) {
                    return Err(Error::Manifest);
                }
                items.push(item);
            }
        }
        Ok((receipts, cursors, items))
    }

    /// Snapshot only. Do not create a state directory, lock or repair files.
    pub fn inspect(&self) -> Result<Report> {
        let (receipts, cursors, items) = self.read()?;
        Ok(Report {
            pending: items.len(),
            receipts: receipts.rows().len(),
            cursors: cursors.rows().len(),
        })
    }
}
