use super::*;
use crate::import::{create_dir, sync_dir};
use std::io::Write;
use tempfile::NamedTempFile;

/// What an approval names. Without a plan the receipt is already recorded.
struct Approved {
    receipts: Ledger,
    saved: Option<Value>,
    plan: Option<Plan>,
}

// Walk each component from an open parent. A directory that is swapped
// for a link between a safety check and rename cannot redirect a write.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn parent(path: &Path) -> Result<fs::File> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut dir = fs::File::open("/")?;
    let parts = path
        .parent()
        .and_then(|p| p.strip_prefix("/").ok())
        .ok_or(Error::Config)?;
    for part in parts.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(Error::Config);
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        dir = openat(&dir, name, flags, Mode::empty())
            .map_err(|_| Error::Config)?
            .into();
    }
    Ok(dir)
}

// NOREPLACE covers directories too: a concurrent creator of an empty
// directory must never lose it to a move into the terminal queue.
pub(crate) fn publish(from: &Path, to: &Path) -> Result<()> {
    check_path(from)?;
    check_path(to)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        let source = parent(from)?;
        let destination = parent(to)?;
        renameat_with(
            &source,
            from.file_name().ok_or(Error::Input)?,
            &destination,
            to.file_name().ok_or(Error::Input)?,
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| Error::Conflict)?;
        destination.sync_all()?;
        source.sync_all()?;
        Ok(())
    }
    #[cfg(windows)]
    {
        // hard_link exclusively creates its name.
        // ponytail: only the common writer lock covers the gap between this
        // check and a folder rename, which may replace an empty folder. Use
        // MoveFileExW without the replace flag if other programs write here.
        if to.try_exists()? {
            return Err(Error::Conflict);
        }
        if from.is_dir() {
            fs::rename(from, to)?;
        } else {
            fs::hard_link(from, to)?;
            fs::remove_file(from)?;
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err(Error::Config)
}

fn stage(state: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(state)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Holds only copies that the next try makes again. `approved` has checked that
/// the folder belongs to this filing.
fn clear_scratch(path: &Path) -> Result<()> {
    check_path(path)?;
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

impl Workspace {
    /// A human confirms the preview outside the CLI. This command runs the
    /// local filesystem transaction in a marked copy or, once the owner turned
    /// it on, in a real inbox.
    pub fn item_apply(&self, id: &str, fingerprint: &str) -> Result<Value> {
        self.apply_checked(id, fingerprint, &|_| Ok(()))
            .or_else(|error| self.filing_refusal().ok_or(error))
    }

    /// The answer once a route receipt exists: None before, then whether the
    /// receipt, the item and the published copies still agree.
    pub(super) fn recorded(
        &self,
        id: &str,
        receipts: &Ledger,
        fingerprint: &str,
        saved: Option<&Value>,
    ) -> Option<std::result::Result<(), &'static str>> {
        let row = receipts
            .rows()
            .iter()
            .find(|row| row["item_id"] == id && row["event"] == "route")?;
        if let Some(problem) = self.claim_problem(id) {
            return Some(Err(problem));
        }
        let (pending, done) = (self.pending.join(id), self.terminal[0].join(id));
        if check_path(&pending).is_err() || check_path(&done).is_err() {
            return Some(Err("unsafe_item"));
        }
        if row["run_id"] != format!("route:{fingerprint}")
            || row["status"] != "done"
            || !done.is_dir()
            || pending.try_exists().unwrap_or(true)
        {
            return Some(Err("terminal_conflict"));
        }
        // The receipt proves the filing, not that its copies stayed as
        // approved.
        if saved.is_some_and(|saved| self.published(saved).is_err()) {
            return Some(Err("unfinished_filing_changed"));
        }
        Some(Ok(()))
    }

    /// The copies of a recorded filing are there and unchanged. The receipt
    /// names this commitment, so its paths are final: a name that became free
    /// or another file at the destination must not change the answer.
    fn published(&self, saved: &Value) -> Result<()> {
        let text = |value: &Value| value.as_str().map(str::to_owned).ok_or(Error::Conflict);
        let destination = text(&saved["destination"])?;
        let target = self.base.join(&destination);
        if !destination.split('/').all(safe_leaf) || overlaps(&self.root, &target) {
            return Err(Error::Conflict);
        }
        let mut folders = BTreeMap::<String, Vec<(String, String)>>::new();
        for file in saved["files"].as_array().ok_or(Error::Conflict)? {
            let (to, hash) = (text(&file["to"])?, text(&file["sha256"])?);
            if !to.split('/').all(safe_leaf) {
                return Err(Error::Conflict);
            }
            if let Some((folder, name)) = to.split_once('/') {
                let files = folders.entry(folder.to_owned()).or_default();
                files.push((name.to_owned(), hash));
                continue;
            }
            check_path(&target.join(&to))?;
            if file_hash(&target.join(&to))? != hash {
                return Err(Error::Conflict);
            }
        }
        for (folder, files) in &folders {
            let files: Vec<_> = files
                .iter()
                .map(|(n, h)| (n.as_str(), h.as_str()))
                .collect();
            check_path(&target.join(folder))?;
            exact(&target.join(folder), &files)?;
        }
        Ok(())
    }

    /// Reads what an approval names and writes nothing. The inner error is the
    /// refusal to show.
    fn approved(
        &self,
        id: &str,
        fingerprint: &str,
    ) -> Result<std::result::Result<Approved, Value>> {
        let receipts = self.filing_receipts()?;
        let journal = self.filing_pin(id);
        let scratch = self.filing_scratch(id);
        for path in [&journal, &scratch] {
            if overlaps(path, &self.receipts) || overlaps(path, &self.cursors) {
                return Err(Error::Config);
            }
            check_path(path)?;
        }
        let saved = if journal.try_exists()? {
            let bytes = read(&journal)?;
            if digest(&bytes) != fingerprint {
                return Ok(Err(hold(&["unfinished_filing_changed"])));
            }
            Some(serde_json::from_slice::<Value>(&bytes).map_err(|_| Error::Conflict)?)
        } else {
            None
        };
        let plan = match self.recorded(id, &receipts, fingerprint, saved.as_ref()) {
            Some(Ok(())) => None,
            Some(Err(problem)) => return Ok(Err(hold(&[problem]))),
            None => match self.inspect_item(id, &receipts, saved.as_ref()) {
                Ok(plan) => Some(plan),
                Err(refusal) => return Ok(Err(refusal)),
            },
        };
        if let Some(plan) = &plan
            && digest(plan.commitment.to_string().as_bytes()) != fingerprint
        {
            // The approval matched the saved plan, so the files have changed.
            let resumed = saved.is_some() && destination::nested(&plan.files);
            return Ok(Err(hold(&[if resumed {
                "unfinished_filing_changed"
            } else {
                "plan_changed"
            }])));
        }
        // The journal comes before the scratch folder and goes after it. So
        // without a journal, whatever has that name is not ours to remove.
        if plan.is_some() && saved.is_none() && scratch.try_exists()? {
            return Err(Error::Conflict);
        }
        Ok(Ok(Approved {
            receipts,
            saved,
            plan,
        }))
    }

    pub(super) fn apply_checked(
        &self,
        id: &str,
        fingerprint: &str,
        step: &impl Fn(&str) -> Result<()>,
    ) -> Result<Value> {
        if !safe_leaf(id) {
            return Ok(hold(&["invalid_id"]));
        }
        if let Some(refusal) = self.filing_refusal() {
            return Ok(refusal);
        }
        if too_long(&self.filing_pin(id)) {
            return Ok(hold(&["unsafe_destination"]));
        }
        // Without a writer lock yet, a refusal must not create one. Everything
        // is checked again under the lock.
        if !self.state.join("achan.lock").try_exists()?
            && let Err(refusal) = self.approved(id, fingerprint)?
        {
            return Ok(refusal);
        }
        let _lock = self.lock()?;
        self.require_filing()?;
        let Approved {
            receipts,
            saved,
            plan,
        } = match self.approved(id, fingerprint)? {
            Ok(approved) => approved,
            Err(refusal) => return Ok(refusal),
        };
        let journal = self.filing_pin(id);
        let Some(plan) = plan else {
            if saved.is_some() {
                self.finish_filing(id)?;
            }
            return Ok(report(
                true,
                "already_applied",
                "The route receipt is already recorded.",
                "Keep the published copies.",
            ));
        };
        let run = format!("route:{fingerprint}");
        let pending = self.pending.join(id);
        let done = self.terminal[0].join(id);
        let bytes = plan.commitment.to_string();
        if saved.is_none() {
            let record = stage(&self.state, bytes.as_bytes())?;
            step("staged intent")?;
            self.require_filing()?;
            publish(record.path(), &journal)?;
            step("intent")?;
        }

        let target = self.base.join(&plan.route.destination);
        let source = if plan.moved { &done } else { &pending };
        // Recheck after publication and before moving the only item directory.
        // On a retry an already-published file must still match the pinned hash.
        // The switch comes last, because the other checks read every file.
        let verify = |complete: bool| -> Result<()> {
            let current = self
                .inspect_item(id, &receipts, Some(&plan.commitment))
                .map_err(|_| Error::SourceChanged)?;
            if current.commitment != plan.commitment {
                return Err(Error::SourceChanged);
            }
            if complete {
                for file in &plan.files {
                    if !target.join(&file.to).try_exists()? {
                        return Err(Error::Conflict);
                    }
                }
            }
            step("verified")?;
            self.require_filing()
        };
        verify(false)?;
        // Nothing publishes a copy again after the item has moved. The preview
        // gives the same answer.
        if plan.moved {
            for file in &plan.files {
                if !target.join(&file.to).try_exists()? {
                    return Ok(hold(&["unfinished_filing_changed"]));
                }
            }
        }
        if saved.is_none()
            && plan.commitment["directory"]["leaf"].is_null()
            && target.try_exists()?
        {
            return Err(Error::Conflict);
        }
        if !target.try_exists()? {
            fs::create_dir(&target)?;
            sync_dir(target.parent().ok_or(Error::Config)?)?;
            step("destination")?;
        }
        let expected_dir = directory(&target)?;
        let raw = source.join(&self.raw);
        // One fixed name for each item, so that a retry finds what a hard stop
        // left behind.
        let scratch = self.filing_scratch(id);
        clear_scratch(&scratch)?;
        let scratch = tempfile::Builder::new()
            .prefix(scratch.file_name().ok_or(Error::Config)?)
            .rand_bytes(0)
            .tempdir_in(&self.state)?;
        let copy_original = |file: &Copy| -> Result<NamedTempFile> {
            let path = raw.join(&file.from);
            check_path(&path)?;
            let input = regular(&path, RequestError::Io).map_err(|_| Error::Input)?;
            let mut copy = NamedTempFile::new_in(&scratch)?;
            if stream_digest(input, &mut copy, || Ok(()))? != file.sha256 {
                return Err(Error::SourceChanged);
            }
            copy.as_file().sync_all()?;
            Ok(copy)
        };
        let ready = || -> Result<()> {
            self.require_filing()?;
            if expected_dir != directory(&target)? {
                return Err(Error::Conflict);
            }
            Ok(())
        };
        let mut folders = BTreeMap::<&str, Vec<(&str, &Copy)>>::new();
        for file in &plan.files {
            if let Some((folder, name)) = file.to.split_once('/') {
                folders.entry(folder).or_default().push((name, file));
            }
        }
        // A folder is built out of sight and appears complete or not at all.
        for (folder, files) in &folders {
            let output = target.join(folder);
            check_path(&output)?;
            let approved: Vec<_> = files
                .iter()
                .map(|(name, file)| (*name, file.sha256.as_str()))
                .collect();
            if output.try_exists()? {
                if saved.is_none() || exact(&output, &approved).is_err() {
                    return Err(Error::Conflict);
                }
                continue;
            }
            if plan.moved {
                return Err(Error::Conflict);
            }
            let build = scratch.path().join(destination::STAGING.1);
            fs::create_dir(&build)?;
            for (name, file) in files {
                copy_original(file)?
                    .persist_noclobber(build.join(name))
                    .map_err(|_| Error::Io)?;
                step("folder copy")?;
            }
            sync_dir(&build)?;
            exact(&build, &approved)?;
            step("staged folder")?;
            ready()?;
            publish(&build, &output)?;
            step("published folder")?;
            exact(&output, &approved)?;
        }
        for file in plan.files.iter().filter(|file| !file.to.contains('/')) {
            let output = target.join(&file.to);
            check_path(&output)?;
            if output.try_exists()? {
                if saved.is_none() || file_hash(&output)? != file.sha256 {
                    return Err(Error::Conflict);
                }
                continue;
            }
            if plan.moved {
                return Err(Error::Conflict);
            }
            let copy = copy_original(file)?;
            step("staged copy")?;
            ready()?;
            publish(copy.path(), &output)?;
            step("published copy")?;
            if file_hash(&output)? != file.sha256 {
                return Err(Error::SourceChanged);
            }
        }
        verify(true)?;
        if !plan.moved {
            create_dir(&self.terminal[0])?;
            step("done directory")?;
            self.require_filing()?;
            publish(&pending, &done)?;
            step("terminal move")?;
        }
        let manifest = done.join(&self.manifest);
        if plan.item.field("status") != "done" {
            let changed = stage(&self.state, &plan.done)?;
            verify(true)?;
            changed.persist(&manifest).map_err(|_| Error::Io)?;
            sync_dir(&done)?;
            step("terminal status")?;
        }
        verify(true)?;
        let row = json!({
            "schema":"inbox-receipt/v1","event":"route","status":"done","run_id":run,
            "item_id":id,"ts":chrono::Local::now().to_rfc3339(),
            "channel":plan.item.field("channel"),"provider":plan.item.field("provider"),
            "kind":plan.item.field("kind"),"dedupe_key":plan.item.field("dedupe_key"),
            "source":plan.commitment["source"],"dest":plan.route.destination,
            "destinations":plan.files.iter().map(|f|format!("{}/{}",plan.route.destination,f.to)).collect::<Vec<_>>(),
            "project":plan.route.project,"classification":plan.route.classification,
            "confidence":plan.route.confidence,
        });
        self.append_receipt(&receipts, &row, &|name| {
            step(name)?;
            // The row is written after this step.
            if name == "sync receipt" {
                self.require_filing()?;
            }
            Ok(())
        })?;
        self.finish_filing(id)?;
        step("finished")?;
        let mut status = report(
            true,
            "applied",
            "Copies verified. The item and its route receipt are complete.",
            "Review cleanup separately with achan item cleanup.",
        );
        status["destination"] = json!(plan.route.destination);
        status["published"] = json!(plan.files.iter().map(|file| &file.to).collect::<Vec<_>>());
        status["truncated"] = json!(false);
        Ok(status)
    }

    /// The journal goes last: while it is there, a retry cleans up again.
    fn finish_filing(&self, id: &str) -> Result<()> {
        clear_scratch(&self.filing_scratch(id))?;
        fs::remove_file(self.filing_pin(id))?;
        sync_dir(&self.state)
    }
}
