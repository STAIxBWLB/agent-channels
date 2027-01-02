//! Filing is a replayable transaction in a marked synthetic workspace, or in
//! a real one after `inbox.filing: live`.
//! The fingerprint binds the preview. It is not proof of human approval.
mod apply;
mod destination;
mod live;
pub(crate) use apply::publish;
pub(crate) use live::Switch;
pub use live::{FilingReport, ForeignRoutes};
#[cfg(test)]
mod ledger_tests;
mod proposal;
#[cfg(test)]
mod tests;

use crate::{
    Error, Ledger, Log, Manifest, RequestError, Result, Workspace,
    import::stream_digest,
    signature::{read_once, regular},
    workspace::{check_path, log, overlaps, single},
};
use proposal::{Route, summary_problems};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

// Both names are relative to their directory: one name, or a folder and a name.
#[derive(Serialize)]
struct Copy {
    from: String,
    to: String,
    sha256: String,
}

struct Plan {
    item: Manifest,
    route: Route,
    files: Vec<Copy>,
    done: Vec<u8>,
    // Never deserialize paths from a recovery file. Derive them from the
    // proposal again, then compare the complete commitment before writing.
    commitment: Value,
    moved: bool,
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

fn safe_leaf(name: &str) -> bool {
    single(name)
        && !name.starts_with('.')
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    read_once(path, 2 * 1024 * 1024, RequestError::Io).map_err(|_| Error::Input)
}

pub(crate) fn file_hash(path: &Path) -> Result<String> {
    let mut input = regular(path, RequestError::Io).map_err(|_| Error::Input)?;
    stream_digest(&mut input, io::sink(), || Ok(()))
}

/// The directory holds exactly these files, at most one folder deep. The
/// listing comes first, so a name that is not on disk is never opened.
fn exact(dir: &Path, files: &[(&str, &str)]) -> Result<()> {
    fn list(dir: &Path, folder: Option<&str>, names: &mut BTreeSet<String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name().into_string().map_err(|_| Error::Input)?;
            if kind.is_dir() && folder.is_none() {
                let before = names.len();
                list(&entry.path(), Some(&name), names)?;
                if names.len() == before {
                    return Err(Error::SourceChanged);
                }
                continue;
            }
            if !kind.is_file() {
                return Err(Error::Input);
            }
            let path = folder.map_or_else(|| name.clone(), |folder| format!("{folder}/{name}"));
            // Finder adds this file when a person opens the folder.
            if name != ".DS_Store" && !names.remove(&path.nfc().collect::<String>()) {
                return Err(Error::SourceChanged);
            }
        }
        Ok(())
    }
    check_path(dir)?;
    let mut names: BTreeSet<_> = files
        .iter()
        .map(|(name, _)| name.nfc().collect::<String>())
        .collect();
    if names.len() != files.len() {
        return Err(Error::SourceChanged);
    }
    list(dir, None, &mut names)?;
    if !names.is_empty() {
        return Err(Error::SourceChanged);
    }
    for (name, hash) in files {
        let path = dir.join(name);
        check_path(&path)?;
        if file_hash(&path)? != *hash {
            return Err(Error::SourceChanged);
        }
    }
    Ok(())
}

/// Other errors, such as a missing permission, keep their own answer.
fn too_long(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|error| error.kind() == io::ErrorKind::InvalidFilename)
}

fn identity(meta: &fs::Metadata) -> Value {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        json!([meta.dev(), meta.ino(), meta.mode()])
    }
    #[cfg(not(unix))]
    json!([
        meta.created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()),
        meta.permissions().readonly()
    ])
}

fn directory(path: &Path) -> Result<Value> {
    check_path(path)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(Error::Input);
    }
    Ok(identity(&meta))
}

fn report(ok: bool, reason: &str, message: &str, next: &str) -> Value {
    json!({"ok":ok,"reason":reason,"message":message,"next":next})
}

fn hold(problems: &[&str]) -> Value {
    let mut seen = BTreeSet::new();
    let problems: Vec<_> = problems
        .iter()
        .copied()
        .filter(|s| seen.insert(*s))
        .collect();
    let next = match problems[0] {
        "invalid_summary" => "Correct the summary parts named in summary_problems.",
        "invalid_manifest" | "invalid_files" | "missing_receipt" | "invalid_received_at" => {
            "Check the item manifest and its intake receipt with achan doctor."
        }
        "nested_too_deep" => {
            "Filing accepts one folder level below the originals. Leave this item for the owner."
        }
        "low_confidence" | "noise" | "handoff" | "confirmation_required" => {
            "Leave this item pending for the person who reviews the inbox."
        }
        "claimed" => "Another tool is working on this item. Wait until it releases its claim.",
        "claims_unreadable" => {
            "Check the claims directory with its owner. Filing waits until every claim can be read."
        }
        "destination_conflict" | "terminal_conflict" => {
            "Keep existing copies. Review the conflicting names before proposing another route."
        }
        "plan_changed" | "original_changed" | "manifest_changed" | "unfinished_filing_changed" => {
            "Keep published copies. Compare the original files, settings and destination with the approved preview."
        }
        _ => "Review the proposal with the owner and run achan item check again.",
    };
    let mut status = report(
        false,
        problems[0],
        "The item cannot be filed. Check the listed problems.",
        next,
    );
    status["problems"] = json!(problems);
    status
}

impl Workspace {
    fn filing_pin(&self, id: &str) -> PathBuf {
        self.state.join(format!("filing-{}.json", digest(id)))
    }

    /// Where apply keeps the unfinished copies of one item. The name is as long
    /// as `destination::STAGING`, which decides whether a path still fits.
    fn filing_scratch(&self, id: &str) -> PathBuf {
        self.state.join(format!(".f{}", &digest(id)[..8]))
    }

    fn inspect_item(
        &self,
        id: &str,
        receipts: &Ledger,
        pin: Option<&Value>,
    ) -> std::result::Result<Plan, Value> {
        if !safe_leaf(id) {
            return Err(hold(&["invalid_id"]));
        }
        if let Some(problem) = self.claim_problem(id) {
            return Err(hold(&[problem]));
        }
        let pending = self.pending.join(id);
        let done = self.terminal[0].join(id);
        if check_path(&pending).is_err() || check_path(&done).is_err() {
            return Err(hold(&["unsafe_item"]));
        }
        let moved = done.exists();
        if moved && (pin.is_none() || pending.exists()) {
            return Err(hold(&["terminal_conflict"]));
        }
        let dir = if moved { &done } else { &pending };
        let mut problems = Vec::new();
        let summary = read(&dir.join(&self.summary)).unwrap_or_default();
        let failed = summary_problems(&summary);
        if !failed.is_empty() {
            problems.push("invalid_summary");
        }
        let held = |problems: &[&str]| {
            let mut status = hold(problems);
            if !failed.is_empty() {
                status["summary_problems"] = json!(failed);
            }
            status
        };
        let route_bytes = read(&dir.join(&self.route)).unwrap_or_default();
        let mut route = Route::parse(&route_bytes, &mut problems);
        let Ok(item) = read(&dir.join(&self.manifest)).and_then(|bytes| Manifest::parse(&bytes))
        else {
            problems.insert(0, "invalid_manifest");
            return Err(held(&problems));
        };
        let completed = moved && item.field("status") == "done";
        if item.field("id") != id
            || (!completed && item.field("status") != "pending")
            || self
                .channels
                .get(item.field("channel"))
                .is_none_or(|channel| channel.provider != item.field("provider"))
        {
            problems.push("invalid_manifest");
        }
        if chrono::DateTime::parse_from_rfc3339(item.field("received_at")).is_err() {
            problems.push("invalid_received_at");
        }
        if item.field("kind") == "transcript" {
            problems.push("handoff");
        }
        if !receipts
            .rows()
            .iter()
            .any(|r| r["item_id"] == id && matches!(r["event"].as_str(), Some("intake" | "ingest")))
        {
            problems.push("missing_receipt");
        }
        let mut files = match route.copies(&item, &self.raw, &mut problems) {
            Ok(files) => files,
            Err(problem) => {
                problems.push(problem);
                return Err(held(&problems));
            }
        };
        let recorded: Vec<_> = files
            .iter()
            .map(|file| (file.from.as_str(), file.sha256.as_str()))
            .collect();
        if exact(&dir.join(&self.raw), &recorded).is_err() {
            problems.push("original_changed");
        }
        if !problems.is_empty() {
            return Err(held(&problems));
        }
        let target = self.base.join(&route.destination);
        if overlaps(&self.root, &target) {
            return Err(hold(&["unsafe_destination"]));
        }
        let (stamp, conflicts) =
            destination::preview(&target, &mut files, pin).map_err(|error| match error {
                Error::Conflict if pin.is_some() => hold(&["unfinished_filing_changed"]),
                Error::Conflict => hold(&["destination_conflict"]),
                _ => hold(&["unsafe_destination"]),
            })?;
        let kept = self.terminal[0].join(id);
        let raw = kept.join(&self.raw);
        let kept = [&self.manifest, &self.summary, &self.route]
            .map(|name| kept.join(name))
            .into_iter()
            .chain(files.iter().map(|file| raw.join(&file.from)))
            // The receipt log is replaced through a file next to it.
            .chain([self.receipts.with_file_name(destination::STAGING.0)])
            .collect();
        if !destination::later_paths_fit(&self.state, kept, &files) {
            return Err(hold(&["unsafe_destination"]));
        }
        let source = self.receipt_dest(id).map_err(|_| hold(&["invalid_id"]))?;
        let mut data = item.data().clone();
        data["status"] = "done".into();
        let done = serde_norway::to_string(&data)
            .map_err(|_| hold(&["invalid_manifest"]))?
            .into_bytes();
        if done.len() > 2 * 1024 * 1024 {
            return Err(hold(&["invalid_manifest"]));
        }
        let mut manifest = digest(item.as_bytes());
        if completed {
            if item.as_bytes() != done {
                return Err(hold(&["manifest_changed"]));
            }
            manifest = pin
                .and_then(|v| v["manifest"].as_str())
                .unwrap_or_default()
                .to_owned();
        }
        let commitment = json!({"schema":"achan-filing/v1","source":source,
            "directory":stamp, "destination":route.destination,"files":files,"conflicts":conflicts,
            "config":self.config_digest,"manifest":manifest,"done":digest(&done),
            "summary":digest(summary),"route":digest(route_bytes)});
        if commitment.to_string().len() > 2 * 1024 * 1024 {
            return Err(hold(&["plan_too_large"]));
        }
        Ok(Plan {
            item,
            route,
            files,
            done,
            commitment,
            moved,
        })
    }

    fn filing_receipts(&self) -> Result<Ledger> {
        check_path(&self.receipts)?;
        if self.receipts.try_exists()? {
            regular(&self.receipts, RequestError::Io).map_err(|_| Error::Receipt)?;
        }
        log(&self.receipts, Log::Receipts)
    }

    pub fn item_check(&self, id: &str) -> Result<Value> {
        let result = self.item_plan(id)?;
        if result["ok"] == false {
            return Ok(hold_from_plan(&result));
        }
        let mut status = report(
            true,
            "valid",
            "The proposal is ready for review.",
            "Run achan item plan for this item.",
        );
        if result["reason"] == "rename_proposed" {
            status["message"] =
                json!("The proposal is valid but filename conflicts require new approval.");
            status["next"] = json!("Run achan item plan and show the owner each alternative name.");
        }
        status["problems"] = json!([]);
        Ok(status)
    }

    pub fn item_plan(&self, id: &str) -> Result<Value> {
        let pin = self.filing_pin(id);
        if too_long(&pin) {
            return Ok(hold(&["unsafe_destination"]));
        }
        check_path(&pin)?;
        let saved = if pin.try_exists()? {
            Some(read(&pin)?)
        } else {
            None
        };
        let previous = saved
            .as_ref()
            .map(|bytes| serde_json::from_slice::<Value>(bytes).map_err(|_| Error::Conflict))
            .transpose()?;
        let receipts = self.filing_receipts()?;
        // After the receipt the approved paths are final, as for the retry.
        let recorded = saved
            .as_ref()
            .zip(previous.as_ref())
            .and_then(|(bytes, pin)| {
                Some((
                    self.recorded(id, &receipts, &digest(bytes), Some(pin))?,
                    pin,
                ))
            });
        let plan = match recorded {
            Some((Ok(()), pin)) => Ok((pin.clone(), true)),
            Some((Err(problem), _)) => Err(hold(&[problem])),
            None => self
                .inspect_item(id, &receipts, previous.as_ref())
                .map(|plan| (plan.commitment, plan.moved)),
        };
        let (plan, moved) = match plan {
            Ok(plan) => plan,
            Err(mut status) => {
                if saved.is_some() {
                    status["unfinished"] = json!(true);
                }
                return Ok(status);
            }
        };
        let commitment = plan.to_string();
        if saved
            .as_ref()
            .is_some_and(|old| old != commitment.as_bytes())
        {
            return Ok(hold(&["unfinished_filing_changed"]));
        }
        let mut status = if saved.is_some() {
            report(
                false,
                "unfinished_filing",
                "A previous apply did not finish. Keep all published copies.",
                "Review this plan and resume only with the original approved fingerprint.",
            )
        } else if plan["conflicts"]
            .as_array()
            .is_some_and(|names| !names.is_empty())
        {
            report(
                true,
                "rename_proposed",
                "The requested names conflict. No files were changed.",
                "Show the owner every alternative name and obtain fresh approval for this exact plan. Discard earlier approvals.",
            )
        } else {
            report(
                true,
                "planned",
                "No files were changed.",
                "Ask the owner to approve these exact copies before applying.",
            )
        };
        let files = plan["files"].as_array().ok_or(Error::Conflict)?;
        if saved.is_some() {
            let target = self
                .base
                .join(plan["destination"].as_str().ok_or(Error::Conflict)?);
            let published: Vec<_> = files
                .iter()
                .filter_map(|copy| copy["to"].as_str())
                .filter(|to| target.join(to).is_file())
                .collect();
            // Nothing publishes a copy again after the item has moved.
            if moved && published.len() != files.len() {
                return Ok(hold(&["unfinished_filing_changed"]));
            }
            status["unfinished_step"] = json!(if moved {
                "settle_item"
            } else if published.len() == files.len() {
                "move_item"
            } else {
                "copy_originals"
            });
            status["published"] = json!(published);
        }
        status["source"] = plan["source"].clone();
        status["destination"] = plan["destination"].clone();
        status["renames"] = json!(
            files
                .iter()
                .map(|copy| json!({"from":copy["from"],"to":copy["to"]}))
                .collect::<Vec<_>>()
        );
        status["conflicts"] = plan["conflicts"].clone();
        status["truncated"] = json!(false);
        status["fingerprint"] = json!(digest(commitment));
        Ok(status)
    }
}

fn hold_from_plan(result: &Value) -> Value {
    let mut status = json!({"ok":false,"reason":result["reason"],"message":result["message"],"next":result["next"],
        "problems":result.get("problems").cloned().unwrap_or_else(||json!([result["reason"]]))});
    if let Some(failed) = result.get("summary_problems") {
        status["summary_problems"] = failed.clone();
    }
    status
}
