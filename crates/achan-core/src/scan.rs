//! Read-only drop inventory and separately confirmed synthetic cleanup.
use crate::{
    Error, Manifest, RequestError, Result, Workspace,
    import::{create_dir, sync_dir},
    item::{file_hash, publish},
    signature::read_once,
    workspace::{Channel, check_path, item_id_matches, overlaps, relative, single},
};
use glob::{MatchOptions, Pattern};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

mod evidence;

const LIMIT: usize = 100;
const FILE_LIMIT: usize = 200;
const DOCUMENT_LIMIT: u64 = 8 * 1024 * 1024;

fn document(file: &Path) -> Result<Vec<u8>> {
    read_once(file, DOCUMENT_LIMIT, RequestError::Io).map_err(|_| Error::Input)
}

fn root_message(file: &Path, channel: &Channel) -> Result<bool> {
    if !matches!(channel.kind.as_str(), "message" | "bundle")
        || !file
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Ok(false);
    }
    let Ok(record) = serde_json::from_slice::<Value>(&document(file)?) else {
        return Ok(false);
    };
    Ok([&record, &record["message"], &record["source"]]
        .into_iter()
        .any(|message| {
            ["id", "message_id", "messageId", "provider_message_id"]
                .iter()
                .any(|key| {
                    let id = &message[*key];
                    id.is_number() || id.as_str().is_some_and(|s| !s.trim().is_empty())
                })
        }))
}

#[derive(Default)]
struct Inventory {
    evidence: evidence::Evidence,
    held: HashSet<String>,
    retained: BTreeMap<String, PathBuf>,
}

impl Workspace {
    // Include historical states as well as the configured queues. A recorded
    // digest suffices for scan. Only an intact terminal original permits trash.
    fn inventory(&self, cleanup: bool) -> Result<Inventory> {
        let mut index = Inventory::default();
        let mut states = BTreeSet::from([self.pending.clone()]);
        if !relative(&self.items) {
            return Err(Error::Config);
        }
        let items = self.root.join(&self.items);
        check_path(&items)?;
        if items.try_exists()? {
            for state in fs::read_dir(&items)? {
                let state = state?;
                if state.file_type()?.is_symlink() {
                    return Err(Error::Config);
                }
                if state.file_type()?.is_dir() {
                    states.insert(state.path());
                }
            }
        }
        if cleanup {
            states.extend(self.terminal.iter().cloned());
        } else {
            // Configured terminals can also be among the states under items/.
            states.retain(|dir| !self.terminal.contains(dir));
        }
        for dir in states {
            check_path(&dir)?;
            if !dir.try_exists()? {
                continue;
            }
            let [done, failed, duplicate, rejected] = &self.terminal;
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    return Err(Error::Config);
                }
                if !kind.is_dir() {
                    continue;
                }
                if !cleanup {
                    index.evidence.record(self, &entry.path(), false)?;
                    continue;
                }
                let item = Manifest::parse(&document(&entry.path().join(&self.manifest))?)?;
                if !item_id_matches(&entry.path(), item.field("id")) {
                    return Err(Error::Manifest);
                }
                // An interrupted filing can leave a pending item in a terminal
                // directory. The directory alone cannot authorize cleanup.
                let terminal = &dir != failed
                    && dir != self.pending
                    && match item.field("status") {
                        "done" => &dir == done,
                        "duplicate" => &dir == duplicate,
                        "rejected" => &dir == rejected,
                        _ => false,
                    };
                for file in item.data()["files"].as_sequence().ok_or(Error::Manifest)? {
                    let hash = file["sha256"]
                        .as_str()
                        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or(Error::Manifest)?
                        .to_ascii_lowercase();
                    let path = file["path"].as_str().ok_or(Error::Manifest)?;
                    // Path would drop an empty or `.` part that filing refuses.
                    if path
                        .split(std::path::is_separator)
                        .any(|part| matches!(part, "" | "."))
                    {
                        return Err(Error::Manifest);
                    }
                    let rel = Path::new(path);
                    // The same depth as filing: a name, or a folder and a name.
                    let depth = rel.strip_prefix(&self.raw).map(|p| p.components().count());
                    if !matches!(depth, Ok(1 | 2)) || !relative(rel) {
                        return Err(Error::Manifest);
                    }
                    let raw = entry.path().join(rel);
                    check_path(&raw)?;
                    if !terminal {
                        index.held.insert(hash);
                        if raw.try_exists()? {
                            index.held.insert(file_hash(&raw)?);
                        }
                    } else if raw.try_exists()? && file_hash(&raw)? == hash {
                        index.retained.insert(hash, raw);
                    }
                }
            }
        }
        if !cleanup {
            // Scan without a lock. Read destinations last so a move out of
            // an active state between the two reads cannot hide the item.
            self.any_terminal(|_, item| {
                index.evidence.record(self, item, true)?;
                Ok(false)
            })?;
        }
        Ok(index)
    }

    fn drop_files(
        &self,
        channel: &Channel,
        cleanup: bool,
    ) -> Result<BTreeMap<PathBuf, (String, bool)>> {
        let patterns = channel
            .drop_ignore
            .iter()
            .map(|pattern| {
                let glob =
                    Pattern::new(&pattern.nfc().collect::<String>()).map_err(|_| Error::Config)?;
                Ok((glob, pattern.contains('/')))
            })
            .collect::<Result<Vec<_>>>()?;
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        let mut files = BTreeMap::new();
        for drop in &channel.drop_paths {
            let root = self.root.join(drop);
            // Every drop has exactly one owner. A message record at an
            // inner root would look like a residual file to its ancestor.
            if !relative(drop)
                || self
                    .channels
                    .values()
                    .flat_map(|c| &c.drop_paths)
                    .filter(|other| overlaps(drop, other))
                    .nth(1)
                    .is_some()
                || [
                    &self.pending,
                    &self.state,
                    &self.receipts,
                    &self.cursors,
                    &self.root.join("requests"),
                    &self.root.join(&self.items),
                ]
                .into_iter()
                .chain(&self.terminal)
                .any(|protected| overlaps(protected, &root))
            {
                return Err(Error::Config);
            }
            let mut dirs = vec![root.clone()];
            while let Some(dir) = dirs.pop() {
                check_path(&dir)?;
                for entry in fs::read_dir(&dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    let filename = entry.file_name();
                    let name = filename.to_str().ok_or(Error::Input)?;
                    let blocked = !single(name);
                    // Cleanup must refuse even an ignored unsupported name.
                    if blocked && (cleanup || !entry.file_type()?.is_file()) {
                        return Err(Error::Input);
                    }
                    let name = name.nfc().collect::<String>();
                    let relative_path = path
                        .strip_prefix(&root)
                        .map_err(|_| Error::Input)?
                        .to_str()
                        .ok_or(Error::Input)?
                        .replace(std::path::MAIN_SEPARATOR, "/")
                        .nfc()
                        .collect::<String>();
                    if matches!(name.as_str(), ".DS_Store" | ".gitkeep")
                        || patterns.iter().any(|(glob, full)| {
                            glob.matches_with(if *full { &relative_path } else { &name }, options)
                        })
                    {
                        continue;
                    }
                    let kind = entry.file_type()?;
                    if kind.is_dir() {
                        if dir != root
                            || !channel
                                .source_kinds
                                .iter()
                                .any(|(key, kind)| kind == "message" && key.nfc().eq(name.chars()))
                        {
                            dirs.push(path);
                        }
                    } else if !kind.is_file() {
                        return Err(Error::Input);
                    } else if dir != root || !root_message(&path, channel)? {
                        let hash = file_hash(&path)?;
                        files.insert(path, (hash, blocked));
                    }
                }
            }
        }
        Ok(files)
    }

    /// A failed source yields a null count. A failed shared index affects every channel.
    pub fn scan_drops(&self, channel: Option<&str>, list: bool) -> Result<Value> {
        if channel.is_some_and(|name| !self.channels.contains_key(name)) {
            return Err(Error::Channel);
        }
        let mut channels: Vec<_> = self
            .channels
            .iter()
            .filter(|(name, _)| channel.is_none_or(|c| *name == c))
            .collect();
        channels.sort_by_key(|(name, _)| *name);
        let index = self.inventory(false);
        let mut unavailable = 0;
        let mut rows = Vec::new();
        for (name, settings) in channels.iter().take(LIMIT) {
            let files = index.as_ref().ok().and_then(|index| {
                let mut files = self.drop_files(settings, false).ok()?;
                files.retain(|_, (hash, _)| !index.evidence.carried.contains(hash));
                Some(files)
            });
            let count = files.as_ref().map(BTreeMap::len);
            let blocked = files
                .as_ref()
                .map(|files| files.values().filter(|(_, blocked)| *blocked).count());
            if files.is_none() {
                unavailable += 1;
            }
            let mut row = json!({"channel":name, "count":count, "blocked":blocked, "available":files.is_some()});
            if list {
                // Blocked files come first, so the limit cannot hide them behind waiting ones.
                let mut paths = BTreeSet::new();
                for (path, (_, blocked)) in files.unwrap_or_default() {
                    let relative = path
                        .strip_prefix(&self.base)
                        .map_err(|_| Error::Config)?
                        .to_str()
                        .ok_or(Error::Input)?
                        .replace(std::path::MAIN_SEPARATOR, "/");
                    paths.insert((!blocked, relative));
                    if paths.len() > FILE_LIMIT {
                        paths.pop_last();
                    }
                }
                row["files"] = Value::Array(
                    paths
                        .into_iter()
                        .map(|(waiting, path)| {
                            json!({"path":path, "state":if waiting { "waiting" } else { "blocked" }})
                        })
                        .collect(),
                );
                row["files_truncated"] = json!(count.is_some_and(|n| n > FILE_LIMIT));
            }
            rows.push(row);
        }
        Ok(json!({
            "channels": rows,
            "truncated": channels.len() > LIMIT,
            "total": channels.len(),
            "unavailable": unavailable,
            "evidence": index.as_ref().ok().map(|i| &i.evidence),
        }))
    }

    /// A preview never acquires a writer lock or creates a directory. Applying
    /// reconstructs the same batch under the intake lock, with a domain-specific digest.
    pub fn cleanup(&self, fingerprint: Option<&str>) -> Result<Value> {
        self.cleanup_with(fingerprint, publish)
    }

    fn cleanup_with(
        &self,
        fingerprint: Option<&str>,
        move_file: impl Fn(&Path, &Path) -> Result<()>,
    ) -> Result<Value> {
        let _lock = if fingerprint.is_some() {
            self.require_synthetic()?;
            let lock = self.lock()?;
            self.require_synthetic()?;
            Some(lock)
        } else {
            None
        };
        let index = self.inventory(true)?;
        let mut candidates = BTreeMap::new();
        let mut held = 0;
        let mut skipped = 0;
        for channel in self.channels.values() {
            candidates.extend(self.drop_files(channel, true)?);
        }
        let mut copies = BTreeMap::new();
        for (file, (hash, _)) in candidates {
            if index.held.contains(&hash) {
                held += 1;
            } else if index.retained.contains_key(&hash) {
                let relative = file
                    .strip_prefix(&self.base)
                    .map_err(|_| Error::Input)?
                    .to_owned();
                copies.insert(relative, hash);
            } else {
                skipped += 1;
            }
        }
        let total = copies.len();
        let batch: Vec<_> = copies.into_iter().take(LIMIT).collect();
        let bytes =
            serde_json::to_vec(&("achan-cleanup/v1", &self.base, &self.config_digest, &batch))
                .map_err(|_| Error::Input)?;
        let token = format!("{:x}", Sha256::digest(bytes));
        let mut moved_to = None;
        if let Some(approved) = fingerprint {
            if approved != token || batch.is_empty() {
                return Err(Error::Conflict);
            }
            // Keep even a partially completed batch after interruption. A
            // fresh private directory preserves the original path of each copy.
            let trash = tempfile::Builder::new()
                .prefix("cleanup-trash-")
                .tempdir_in(&self.state)?
                .keep();
            sync_dir(&self.state)?;
            moved_to = Some(
                trash
                    .strip_prefix(&self.base)
                    .map_err(|_| Error::Input)?
                    .to_owned(),
            );
            let move_one = |relative: &Path, hash: &str| -> Result<()> {
                let source = self.base.join(relative);
                let target = trash.join(relative);
                let parent = target.parent().ok_or(Error::Input)?;
                check_path(&target)?;
                if target.try_exists()?
                    || file_hash(&index.retained[hash])? != *hash
                    || file_hash(&source)? != *hash
                {
                    return Err(Error::SourceChanged);
                }
                self.require_synthetic()?;
                create_dir(parent)?;
                move_file(&source, &target)
            };
            for (confirmed, (relative, hash)) in batch.iter().enumerate() {
                if let Err(error) = move_one(relative, hash) {
                    // A rename can succeed before a directory sync fails.
                    // Never imply that the failing copy is still at source.
                    return Ok(json!({
                        "ok": false, "reason": "cleanup_incomplete",
                        "message": "Cleanup stopped. Some files may have moved.",
                        "next": "Inspect the trash and source paths before previewing and approving the remaining copies again.",
                        "applied": false, "trash": moved_to, "fingerprint": token,
                        "confirmed_moved": confirmed, "count": batch.len(),
                        "interrupted_at": relative, "source_changed": error == Error::SourceChanged
                    }));
                }
            }
        }
        let names: Vec<_> = batch.iter().map(|(name, _)| name).collect();
        Ok(json!({
            "copies":names, "count":batch.len(), "total":total, "truncated":total>LIMIT,
            "fingerprint":token, "applied":fingerprint.is_some(), "skipped":skipped,
            "held":held, "moved":if fingerprint.is_some() {batch.len()} else {0}, "trash":moved_to
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Drop, Outcome};

    mod history;
    mod rejected;

    fn fixture() -> (tempfile::TempDir, Workspace, PathBuf) {
        let root = crate::linkless_tempdir();
        fs::write(
            root.path().join("workspace.config.yaml"),
            r#"inbox:
  root: inbox
  channels:
    stream:
      provider: fixture
      kind: bundle
      drop_paths: [drop/stream]
      source_kinds: {messages: message, files: attachment}
      drop_ignore: ["*.tmp", "ignored/**/*.cache", "무시.txt"]
"#,
        )
        .unwrap();
        let ws = Workspace::load_unlinked(root.path()).unwrap();
        let dir = ws.root.join("drop/stream");
        fs::create_dir_all(dir.join("files")).unwrap();
        (root, ws, dir)
    }

    fn request(file: &Path) -> Drop<'_> {
        Drop {
            file,
            channel: "stream",
            provider_id: None,
        }
    }

    #[test]
    fn scan_ignores_regular_sibling_rejected() {
        let (root, ws, drop) = fixture();
        fs::write(drop.join("new.txt"), "new").unwrap();
        let baseline = ws.scan_drops(None, false).unwrap();
        assert_eq!(baseline["channels"][0]["count"], 1);
        let cleanup = ws.cleanup(None).unwrap();
        fs::write(root.path().join("rejected"), "unrelated").unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap(), baseline);
        assert_eq!(ws.cleanup(None).unwrap(), cleanup);
    }

    #[test]
    fn import_ignores_regular_sibling_rejected() {
        let (root, ws, drop) = fixture();
        let file = drop.join("new.txt");
        fs::write(&file, "new").unwrap();
        let rejected = root.path().join("rejected");
        fs::write(&rejected, "unrelated").unwrap();
        assert_eq!(ws.import(request(&file)), Ok(Outcome::Imported));
        assert_eq!(ws.import(request(&file)), Ok(Outcome::Duplicate));
        assert_eq!(
            ws.scan_drops(None, false).unwrap()["channels"][0]["count"],
            0
        );
        assert_eq!(fs::read_to_string(rejected).unwrap(), "unrelated");
    }

    #[test]
    fn configured_rejected_file_still_blocks_scan_and_import() {
        let (_root, ws, drop) = fixture();
        let file = drop.join("new.txt");
        fs::write(&file, "new").unwrap();
        fs::create_dir_all(ws.terminal[3].parent().unwrap()).unwrap();
        fs::write(&ws.terminal[3], "misconfigured").unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
        assert_eq!(ws.import(request(&file)), Err(Error::Io));
    }

    #[cfg(unix)]
    #[test]
    fn sibling_rejected_link_to_a_regular_file_is_still_refused() {
        let (root, ws, drop) = fixture();
        let file = drop.join("new.txt");
        fs::write(&file, "new").unwrap();
        std::os::unix::fs::symlink(&file, root.path().join("rejected")).unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
        assert!(matches!(
            ws.import(request(&file)),
            Err(Error::Terminal { path, .. }) if path == "../rejected"
        ));
    }

    #[test]
    fn scan_reads_active_states_before_terminal_folders() {
        let (root, ws, _) = fixture();
        let sibling = root.path().join("rejected");
        let working = ws.root.join(&ws.items).join("working");
        // The first error tells us which folder was read first. A missing
        // active manifest gives Input, a malformed terminal one gives Manifest.
        for terminal in ws.terminal.iter().chain([&sibling]) {
            let item = terminal.join("broken");
            fs::create_dir_all(&item).unwrap();
            fs::write(item.join(&ws.manifest), "[").unwrap();
            assert_eq!(ws.inventory(false).err(), Some(Error::Manifest));
            for active in [&ws.pending, &working] {
                let missing = active.join("incomplete");
                fs::create_dir_all(&missing).unwrap();
                assert_eq!(ws.inventory(false).err(), Some(Error::Input));
                fs::remove_dir(missing).unwrap();
            }
            fs::remove_file(item.join(&ws.manifest)).unwrap();
            fs::remove_dir(item).unwrap();
        }
    }

    #[test]
    fn scan_counts_files_by_evidence_in_any_state_and_ignores_records() {
        let (_root, ws, dir) = fixture();
        let primary = dir.join("message.json");
        fs::write(&primary, r#"{"message_id":"fixture"}"#).unwrap();
        let linked = dir.join("files/첨부.txt");
        fs::write(&linked, "linked copy").unwrap();
        let metadata = dir.join("note.txt");
        fs::write(&metadata, "metadata").unwrap();
        let extra = [
            ("attachment".to_owned(), linked.clone()),
            ("metadata".to_owned(), metadata.clone()),
        ];
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Ok(Outcome::Imported)
        );
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Ok(Outcome::Duplicate)
        );
        // Simulate interruption between publishing the whole directory and its receipt.
        fs::remove_file(&ws.receipts).unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Ok(Outcome::Recovered)
        );
        assert_eq!(ws.import(request(&linked)), Ok(Outcome::Duplicate));
        let (receipts, _, items) = ws.read(true).unwrap();
        assert_eq!(receipts.rows().len(), 1);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].data()["files"][1]["role"].as_str(),
            Some("attachment")
        );
        assert_eq!(
            items[0].data()["files"][2]["role"].as_str(),
            Some("metadata")
        );
        ws.verify_raw(&items[0]).unwrap();
        let saved = ws.pending.join(items[0].field("id")).join("raw/첨부.txt");
        fs::write(&saved, "changed").unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Err(Error::Conflict)
        );
        fs::write(&saved, "linked copy").unwrap();
        fs::write(&metadata, "changed").unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Err(Error::Conflict)
        );
        fs::write(&metadata, "metadata").unwrap();

        // Independent expected set: exactly the two non-carried Korean files.
        // Different directories keep the two Unicode forms distinct on macOS.
        fs::write(
            dir.join("nested.json"),
            r#"{"schema":"kakao-msg/v1","message":{"id":"fixture"}}"#,
        )
        .unwrap();
        for name in [
            "new.json",
            ".gitkeep",
            ".DS_Store",
            "messages/deep/body",
            "files/noise.tmp",
            "ignored/nested/cache.cache",
        ] {
            let file = dir.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, r#"{"message_id":123}"#).unwrap();
        }
        for (folder, name) in [
            ("first", "자료.txt".nfc().collect::<String>()),
            ("second", "자료.txt".nfd().collect::<String>()),
        ] {
            let parent = dir.join(folder);
            fs::create_dir_all(&parent).unwrap();
            fs::write(parent.join(name), "residual").unwrap();
            fs::write(parent.join("무시.txt".nfd().collect::<String>()), "ignored").unwrap();
        }
        let count = || ws.scan_drops(None, false).unwrap()["channels"][0]["count"].clone();
        assert_eq!(count(), 2);
        let archive = ws.root.join("items/old-state");
        fs::create_dir_all(&archive).unwrap();
        let id = items[0].field("id");
        let done = ws.terminal[0].join(id);
        fs::create_dir_all(&ws.terminal[0]).unwrap();
        fs::rename(ws.pending.join(id), &done).unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Ok(Outcome::Duplicate)
        );
        fs::write(done.join("raw/첨부.txt"), "changed").unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Err(Error::Conflict)
        );
        fs::rename(&done, archive.join(id)).unwrap();
        assert_eq!(
            ws.import_files(request(&primary), &extra),
            Err(Error::Conflict)
        );
        assert_eq!(count(), 2);
        fs::remove_file(archive.join(id).join("raw/첨부.txt")).unwrap();
        assert_eq!(count(), 2);
        fs::write(archive.join(id).join("manifest.yaml"), "[").unwrap();
        assert!(count().is_null());
    }

    #[cfg(unix)]
    #[test]
    fn scan_counts_blocked_names_after_ignores_and_evidence() {
        let (_root, ws, dir) = fixture();
        let plain = dir.join("plain.txt");
        fs::write(&plain, "plain").unwrap();
        fs::write(dir.join("a:b.txt"), "first").unwrap();
        fs::write(dir.join("files/c:d.txt"), "second").unwrap();
        fs::write(dir.join("files/skip:me.tmp"), "ignored").unwrap();
        let report = ws.scan_drops(None, false).unwrap();
        assert_eq!(report["channels"][0]["count"], 3);
        assert_eq!(report["channels"][0]["blocked"], 2);
        assert_eq!(report["unavailable"], 0);
        assert!(report["channels"][0].get("files").is_none());
        assert!(!report.to_string().contains("a:b.txt"));
        assert_eq!(ws.cleanup(None), Err(Error::Input));
        assert_eq!(ws.import(request(&dir.join("a:b.txt"))), Err(Error::Input));
        assert!(!ws.state.exists());

        assert_eq!(ws.import(request(&plain)), Ok(Outcome::Imported));
        fs::write(dir.join("other:copy.txt"), "plain").unwrap();
        let report = ws.scan_drops(None, true).unwrap();
        assert_eq!(report["channels"][0]["count"], 2);
        assert_eq!(report["channels"][0]["blocked"], 2);
        assert_eq!(
            report["channels"][0]["files"],
            json!([
                {"path":"inbox/drop/stream/a:b.txt","state":"blocked"},
                {"path":"inbox/drop/stream/files/c:d.txt","state":"blocked"}
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn ignored_blocked_file_still_refuses_cleanup_and_links_still_block_scan() {
        let (_root, ws, dir) = fixture();
        fs::write(dir.join("a:b.tmp"), "ignored").unwrap();
        let scan = ws.scan_drops(None, true).unwrap();
        assert_eq!(scan["channels"][0]["blocked"], 0);
        assert_eq!(scan["channels"][0]["files"], json!([]));
        assert_eq!(ws.cleanup(None), Err(Error::Input));
        std::os::unix::fs::symlink(dir.join("a:b.tmp"), dir.join("bad:link")).unwrap();
        let scan = ws.scan_drops(None, true).unwrap();
        assert_eq!(scan["unavailable"], 1);
        assert!(scan["channels"][0]["count"].is_null());
        assert!(scan["channels"][0]["blocked"].is_null());
        assert_eq!(scan["channels"][0]["files"], json!([]));
    }

    #[test]
    fn a_channel_left_out_of_a_full_scan_can_be_scanned_by_name() {
        let (_root, mut ws, dir) = fixture();
        fs::write(dir.join("waiting.txt"), "waiting").unwrap();
        // The other names sort before `stream`, so it is the one left out.
        for total in [100, 101] {
            while ws.channels.len() < total {
                let empty = Channel {
                    provider: "fixture".into(),
                    kind: "file".into(),
                    source_kinds: Default::default(),
                    drop_paths: vec![],
                    drop_ignore: vec![],
                };
                ws.channels
                    .insert(format!("n{:03}", ws.channels.len()), empty);
            }
            let report = ws.scan_drops(None, false).unwrap();
            let rows = report["channels"].as_array().unwrap();
            assert_eq!(report["total"], total);
            assert_eq!(report["truncated"], total == 101);
            assert_eq!(rows.len(), 100);
            let listed = rows.iter().any(|row| row["channel"] == "stream");
            assert_eq!(listed, total == 100);
        }
        for list in [false, true] {
            let report = ws.scan_drops(Some("stream"), list).unwrap();
            assert_eq!(report["truncated"], false);
            assert_eq!(report["channels"][0]["count"], 1);
            assert_eq!(report["channels"][0].get("files").is_some(), list);
        }
    }

    #[test]
    fn drop_scan_caps_sorted_paths_per_channel_without_limiting_counts() {
        let (_root, mut ws, dir) = fixture();
        let other = ws.root.join("drop/other");
        fs::create_dir(&other).unwrap();
        let settings = Channel {
            provider: "fixture".into(),
            kind: "file".into(),
            source_kinds: Default::default(),
            drop_paths: vec!["drop/other".into()],
            drop_ignore: vec![],
        };
        ws.channels.insert("other".into(), settings);
        for i in (0..200).rev() {
            let name = format!("n{i:03}.txt");
            fs::write(dir.join(&name), "first").unwrap();
            fs::write(other.join(&name), "second").unwrap();
        }
        fs::write(dir.join("files/a.txt"), "nested").unwrap();
        fs::write(dir.join("files.txt"), "flat").unwrap();
        let report = ws.scan_drops(None, true).unwrap();
        let rows = report["channels"].as_array().unwrap();
        assert_eq!(rows[0]["count"], 200);
        assert_eq!(rows[0]["files_truncated"], false);
        assert_eq!(rows[0]["files"].as_array().unwrap().len(), 200);
        assert_eq!(rows[1]["count"], 202);
        assert_eq!(rows[1]["files_truncated"], true);
        let files = rows[1]["files"].as_array().unwrap();
        assert_eq!(files.len(), 200);
        assert_eq!(files[0]["path"], "inbox/drop/stream/files.txt");
        assert_eq!(files[1]["path"], "inbox/drop/stream/files/a.txt");
        assert_eq!(files[199]["path"], "inbox/drop/stream/n197.txt");
    }

    #[cfg(unix)]
    #[test]
    fn a_full_list_keeps_blocked_files_that_sort_last() {
        let (_root, ws, dir) = fixture();
        for i in 0..200 {
            fs::write(dir.join(format!("n{i:03}.txt")), "waiting").unwrap();
        }
        for name in ["z:2.txt", "z:1.txt"] {
            fs::write(dir.join(name), "blocked").unwrap();
        }
        let report = ws.scan_drops(None, true).unwrap();
        let row = &report["channels"][0];
        assert_eq!(row["count"], 202);
        assert_eq!(row["files_truncated"], true);
        let files = row["files"].as_array().unwrap();
        assert_eq!(files.len(), 200);
        for (file, path, state) in [
            (&files[0], "z:1.txt", "blocked"),
            (&files[1], "z:2.txt", "blocked"),
            (&files[2], "n000.txt", "waiting"),
            (&files[199], "n197.txt", "waiting"),
        ] {
            let path = format!("inbox/drop/stream/{path}");
            assert_eq!(*file, json!({"path":path, "state":state}));
        }
    }

    #[test]
    fn bad_paths_and_patterns_never_report_zero_or_create_a_lock() {
        let (_root, mut ws, dir) = fixture();
        assert_eq!(ws.scan_drops(Some("missing"), false), Err(Error::Channel));
        let primary = dir.join("fixture");
        fs::write(&primary, "sample").unwrap();
        for role in ["primary", "attachment"] {
            assert_eq!(
                ws.import_files(request(&primary), &[(role.into(), primary.clone())]),
                Err(Error::Input)
            );
        }
        for bad in ["../stream", "items/done", "drop/absent"] {
            ws.channels.get_mut("stream").unwrap().drop_paths = vec![bad.into()];
            let report = ws.scan_drops(None, false).unwrap();
            assert_eq!(report["unavailable"], 1);
            assert!(report["channels"][0]["count"].is_null());
        }
        let channel = ws.channels.get_mut("stream").unwrap();
        channel.drop_paths = vec!["drop/stream".into()];
        channel.drop_ignore = vec!["bad**glob".into()];
        assert_eq!(
            ws.scan_drops(Some("stream"), false).unwrap()["unavailable"],
            1
        );
        assert!(ws.cleanup(Some("unmarked")).is_err());
        assert!(!ws.state.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_blocked_name_keeps_the_count_unavailable() {
        use std::os::unix::fs::PermissionsExt;

        let (_root, ws, dir) = fixture();
        let file = dir.join("no:access");
        fs::write(&file, "unreadable").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged test runner can still open mode 000 files.
        if fs::File::open(&file).is_ok() {
            fs::hard_link(&file, dir.join("second.tmp")).unwrap();
        }
        let report = ws.scan_drops(None, true).unwrap();
        assert_eq!(report["unavailable"], 1);
        assert!(report["channels"][0]["count"].is_null());
        assert!(report["channels"][0]["blocked"].is_null());
        assert_eq!(report["channels"][0]["files"], json!([]));
    }

    #[cfg(unix)]
    #[test]
    fn linked_nested_directory_is_unavailable() {
        let (root, ws, dir) = fixture();
        std::os::unix::fs::symlink(root.path(), dir.join("files/linked")).unwrap();
        let report = ws.scan_drops(None, false).unwrap();
        assert_eq!(report["channels"][0]["available"], false);
        assert!(report["channels"][0]["count"].is_null());
        assert!(ws.cleanup(None).is_err());
    }

    #[test]
    fn nested_drop_roots_cannot_claim_the_same_message() {
        let (_root, mut ws, dir) = fixture();
        fs::write(dir.join("files/record.json"), r#"{"message_id":"fixture"}"#).unwrap();
        let scan = |ws: &Workspace| {
            ws.scan_drops(Some("stream"), false).unwrap()["channels"][0]["count"].clone()
        };
        assert_eq!(scan(&ws), 1);
        for paths in [
            ["drop/stream", "drop/stream/files"],
            ["drop/stream/files", "drop/stream"],
        ] {
            ws.channels.get_mut("stream").unwrap().drop_paths = paths.map(PathBuf::from).to_vec();
            assert!(scan(&ws).is_null());
            assert_eq!(ws.cleanup(None), Err(Error::Config));
        }
        ws.channels.get_mut("stream").unwrap().drop_paths = vec!["drop/stream/files".into()];
        assert_eq!(scan(&ws), 0);
    }

    fn mark_done(ws: &Workspace, id: &str) -> PathBuf {
        let done = ws.terminal[0].join(id);
        fs::create_dir_all(&ws.terminal[0]).unwrap();
        fs::rename(ws.pending.join(id), &done).unwrap();
        let record = done.join(&ws.manifest);
        let mut data: serde_norway::Value =
            serde_norway::from_slice(&fs::read(&record).unwrap()).unwrap();
        data["status"] = "done".into();
        fs::write(record, serde_norway::to_string(&data).unwrap()).unwrap();
        done
    }

    #[test]
    fn invalid_item_records_never_hide_or_release_a_drop_copy() {
        let (root, ws, dir) = fixture();
        let file = dir.join("file.txt");
        fs::write(&file, "preserve").unwrap();
        ws.import(request(&file)).unwrap();
        let id = ws.pending_ids().unwrap().remove(0);
        let record = mark_done(&ws, &id).join(&ws.manifest);
        let mut data: serde_norway::Value =
            serde_norway::from_slice(&fs::read(&record).unwrap()).unwrap();
        let write = |v: &serde_norway::Value| {
            fs::write(&record, serde_norway::to_string(v).unwrap()).unwrap()
        };
        fs::write(root.path().join(".achan-filing"), "synthetic-v1\n").unwrap();
        let preview = ws.cleanup(None).unwrap();
        assert_eq!(preview["count"], 1);
        let approval = preview["fingerprint"].as_str();
        for (key, bad) in [("schema", "unknown/v1"), ("provider", ""), ("id", "other")] {
            let mut broken = data.clone();
            broken[key] = bad.into();
            write(&broken);
            assert!(
                ws.scan_drops(None, false).unwrap()["channels"][0]["count"].is_null(),
                "{key}"
            );
            assert_eq!(ws.cleanup(None), Err(Error::Manifest));
            assert_eq!(ws.cleanup(approval), Err(Error::Manifest));
            assert_eq!(fs::read_to_string(&file).unwrap(), "preserve");
        }
        let mut unsafe_path = data.clone();
        unsafe_path["files"][0]["path"] = "../file.txt".into();
        write(&unsafe_path);
        assert!(ws.scan_drops(None, false).unwrap()["channels"][0]["count"].is_null());
        assert_eq!(ws.cleanup(approval), Err(Error::Manifest));
        data["status"] = "pending".into();
        write(&data);
        assert_eq!(ws.cleanup(None).unwrap()["count"], 0);
        assert!(ws.cleanup(approval).is_err());
        assert!(file.exists());
    }

    #[test]
    fn normalized_drop_aliases_block_scan_and_cleanup_before_any_move() {
        let (_root, mut ws, dir) = fixture();
        let first = PathBuf::from("drop/stream/수신함");
        let second = PathBuf::from("drop/stream/수신함".nfd().collect::<String>());
        assert_ne!(first, second);
        // APFS can resolve both spellings to one directory. Use the same
        // conservative check on filesystems that preserve both names.
        for root in [&first, &second] {
            let folder = ws.root.join(root);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("copy"), "fixture").unwrap();
        }
        let scan =
            |ws: &Workspace| ws.scan_drops(None, false).unwrap()["channels"][0]["count"].clone();
        ws.channels.get_mut("stream").unwrap().drop_paths = vec![first.clone(), second.clone()];
        assert!(scan(&ws).is_null());
        assert_eq!(ws.cleanup(None), Err(Error::Config));
        assert!(overlaps(&first, &second.join("nested")));
        assert!(overlaps(&second, &first.join("nested")));
        assert!(!overlaps(&second, Path::new("drop/stream/수신함2")));
        ws.channels.get_mut("stream").unwrap().drop_paths = vec![first];
        assert_eq!(scan(&ws), 1);
        assert!(!ws.state.exists());
        assert!(dir.join("수신함/copy").exists());
    }

    #[test]
    fn interrupted_cleanup_reports_the_recovery_directory_and_requires_new_approval() {
        let (root, ws, dir) = fixture();
        let a = dir.join("a");
        let b = dir.join("b");
        fs::write(&a, "kept").unwrap();
        fs::write(&b, "kept").unwrap();
        ws.import(request(&a)).unwrap();
        let id = ws.pending_ids().unwrap().remove(0);
        mark_done(&ws, &id);
        fs::write(root.path().join(".achan-filing"), "synthetic-v1\n").unwrap();
        let preview = ws.cleanup(None).unwrap();
        let approval = preview["fingerprint"].as_str();
        let partial = ws
            .cleanup_with(approval, |from, to| {
                if from == b {
                    Err(Error::Io)
                } else {
                    publish(from, to)
                }
            })
            .unwrap();
        assert_eq!(partial["ok"], false);
        assert_eq!(partial["reason"], "cleanup_incomplete");
        assert_eq!(partial["confirmed_moved"], 1);
        assert_eq!(partial["interrupted_at"], preview["copies"][1]);
        let trash = root.path().join(partial["trash"].as_str().unwrap());
        assert_eq!(
            fs::read_to_string(trash.join(a.strip_prefix(root.path()).unwrap())).unwrap(),
            "kept"
        );
        assert!(!a.exists());
        assert_eq!(ws.cleanup(approval), Err(Error::Conflict));
        assert!(b.exists());
        let next = ws.cleanup(None).unwrap();
        assert_eq!(next["count"], 1);
        assert_eq!(
            ws.cleanup(next["fingerprint"].as_str()).unwrap()["moved"],
            1
        );
    }

    #[test]
    fn nested_originals_hold_or_release_a_drop_copy_like_flat_ones() {
        let (_root, ws, dir) = fixture();
        let nest = |name: &str| {
            let copy = dir.join("files").join(name);
            fs::write(&copy, name).unwrap();
            ws.import(request(&copy)).unwrap();
            let (_, _, items) = ws.read(true).unwrap();
            let row = format!("raw/{name}");
            let item = items
                .iter()
                .find(|item| item.data()["files"][0]["path"].as_str() == Some(&row))
                .unwrap();
            let id = item.field("id").to_owned();
            let item = ws.pending.join(&id);
            fs::create_dir(item.join("raw/attachments")).unwrap();
            fs::rename(item.join(&row), item.join("raw/attachments").join(name)).unwrap();
            let path = item.join("manifest.yaml");
            let text = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                text.replace(&row, &format!("raw/attachments/{name}")),
            )
            .unwrap();
            id
        };
        let filed = nest("filed.txt");
        nest("pending.txt");
        assert_eq!(ws.cleanup(None).unwrap()["count"], 0);
        let done = mark_done(&ws, &filed);
        let preview = ws.cleanup(None).unwrap();
        assert_eq!(preview["count"], 1, "{preview}");
        // Compared as a path, because the separator differs by platform.
        assert_eq!(
            Path::new(preview["copies"][0].as_str().unwrap()),
            dir.strip_prefix(&ws.base).unwrap().join("files/filed.txt")
        );
        // A pending item with the same bytes in its folder holds the copy.
        let twin = ws.pending.join(&filed);
        fs::create_dir(&twin).unwrap();
        let text = fs::read_to_string(done.join("manifest.yaml")).unwrap();
        fs::write(
            twin.join("manifest.yaml"),
            text.replace("status: done", "status: pending"),
        )
        .unwrap();
        let held = ws.cleanup(None).unwrap();
        assert_eq!((&held["count"], &held["held"]), (&json!(0), &json!(2)));
        fs::remove_dir_all(&twin).unwrap();
        // A changed original proves nothing about the copy in the drop folder.
        let original = done.join("raw/attachments/filed.txt");
        fs::write(&original, "changed").unwrap();
        let changed = ws.cleanup(None).unwrap();
        assert_eq!(
            (&changed["count"], &changed["copies"]),
            (&json!(0), &json!([]))
        );
        fs::write(&original, "filed.txt").unwrap();
        let manifest = done.join("manifest.yaml");
        let text = fs::read_to_string(&manifest).unwrap();
        for path in [
            "raw/a/b/filed.txt",
            "raw/../filed.txt",
            "../filed.txt",
            "raw/attachments//filed.txt",
            "raw/attachments/./filed.txt",
            #[cfg(windows)]
            "raw/attachments\\.\\filed.txt",
            "raw",
        ] {
            fs::write(&manifest, text.replace("raw/attachments/filed.txt", path)).unwrap();
            assert!(ws.cleanup(None).is_err(), "{path}");
        }
    }

    #[test]
    fn cleanup_requires_a_separate_unchanged_preview_and_a_verified_retained_copy() {
        let (root, ws, dir) = fixture();
        let copy = dir.join("files/fixture.txt");
        fs::write(&copy, "kept").unwrap();
        ws.import(request(&copy)).unwrap();
        let id = ws.pending_ids().unwrap().remove(0);
        let done = mark_done(&ws, &id);
        let original = done.join("raw/fixture.txt");
        let preview = ws.cleanup(None).unwrap();
        let approval = preview["fingerprint"].as_str();
        assert_eq!(preview["count"], 1);
        assert_eq!(preview["applied"], false);
        assert!(ws.cleanup(approval).is_err());
        fs::write(root.path().join(".achan-filing"), "synthetic-v1\n").unwrap();
        for held in [&ws.pending, &ws.terminal[1]] {
            let item = held.join(&id);
            fs::create_dir_all(&item).unwrap();
            fs::copy(done.join("manifest.yaml"), item.join("manifest.yaml")).unwrap();
            assert_eq!(ws.cleanup(None).unwrap()["count"], 0);
            assert!(ws.cleanup(approval).is_err());
            fs::remove_file(item.join("manifest.yaml")).unwrap();
            fs::remove_dir(item).unwrap();
        }
        fs::write(&copy, "changed").unwrap();
        assert!(ws.cleanup(approval).is_err());
        fs::write(&copy, "kept").unwrap();
        fs::write(&original, "changed").unwrap();
        assert!(ws.cleanup(approval).is_err());
        fs::write(&original, "kept").unwrap();
        assert!(ws.cleanup(Some("unrelated")).is_err());
        assert!(copy.exists());
        let result = ws.cleanup(approval).unwrap();
        assert_eq!(result["applied"], true);
        assert_eq!(result["moved"], 1);
        assert!(!copy.exists());
        assert_eq!(fs::read_to_string(&original).unwrap(), "kept");
        let trash = root.path().join(result["trash"].as_str().unwrap());
        assert_eq!(
            fs::read_to_string(trash.join(copy.strip_prefix(root.path()).unwrap())).unwrap(),
            "kept"
        );
        assert!(ws.cleanup(approval).is_err());
    }
}
