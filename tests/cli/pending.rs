use super::*;
use unicode_normalization::UnicodeNormalization;

const PENDING: &str = "inbox/items/pending";

fn forms() -> (String, String) {
    let nfc: String = "합성-항목-é".nfc().collect();
    let nfd = nfc.nfd().collect();
    assert_ne!(nfc, nfd);
    (nfc, nfd)
}

/// Whether this file system opens an NFD name through its NFC form.
fn folds(root: &Path) -> bool {
    let (nfc, nfd) = forms();
    let probe = tempfile::tempdir_in(root).unwrap();
    fs::create_dir(probe.path().join(nfd)).unwrap();
    probe.path().join(nfc).exists()
}

/// Import one drop, then give the item another ID and directory name.
fn imported_as(root: &Path, id: &str, name: &str) {
    assert!(import_file(root).contains("imported"));
    let pending = root.join(PENDING);
    let item = fs::read_dir(&pending).unwrap().next().unwrap().unwrap();
    let old = item.file_name().into_string().unwrap();
    for file in [
        item.path().join("manifest.yaml"),
        root.join("inbox/_state/index.jsonl"),
    ] {
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains(&old));
        fs::write(file, text.replace(&old, id)).unwrap();
    }
    fs::rename(item.path(), pending.join(name)).unwrap();
}

fn place(root: &Path, name: &str, id: &str) {
    let item = root.join(PENDING).join(name);
    fs::create_dir_all(&item).unwrap();
    let manifest = include_str!("../fixtures/manifest.yaml").replace("legacy-001", id);
    fs::write(item.join("manifest.yaml"), manifest).unwrap();
}

fn receipt(root: &Path, id: &str) {
    use std::io::Write;
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("index.jsonl"))
        .unwrap();
    let row = serde_json::json!({"schema":"inbox-receipt/v1","event":"intake","item_id":id});
    writeln!(log, "{row}").unwrap();
}

/// Every diagnostic reports the same counts, names nothing and writes nothing.
fn held(root: &Path, total: usize, reasons: Value) {
    let count: u64 = reasons
        .as_object()
        .unwrap()
        .values()
        .map(|n| n.as_u64().unwrap())
        .sum();
    let expected = serde_json::json!({
        "total": total, "accepted": total as u64 - count, "held": count, "reasons": reasons,
    });
    let names: Vec<_> = fs::read_dir(root.join(PENDING))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let before = snapshot(root);
    for (args, code) in [
        (&["doctor", "--json"][..], 1),
        (&["status", "--json"], 0),
        (&["doctor", "--receipts", "--json"], 1),
        (&["doctor"], 1),
        (&["status"], 0),
    ] {
        let text = check(achan(root).args(args).output().unwrap(), code);
        for name in &names {
            assert!(!text.contains(name.as_str()));
            assert!(!text.contains(&name.nfc().collect::<String>()));
        }
        assert!(!text.contains(PENDING));
        if args.contains(&"--json") {
            let doc: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(doc["ok"], false);
            assert_eq!(doc["pending"], expected, "{args:?}");
        } else {
            for cause in expected["reasons"].as_object().unwrap().keys() {
                assert!(text.contains(cause), "{cause}");
            }
        }
        assert_eq!(before, snapshot(root));
    }
}

fn import_refused(root: &Path) {
    let before = snapshot(root);
    let args = ["drop", "import", SECRET, "--channel", "incoming", "--json"];
    let out = achan(root).args(args).output().unwrap();
    let message = String::from_utf8_lossy(&out.stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(check(out, 1).is_empty());
    assert!(message.contains("invalid item manifest"), "{message}");
    assert_eq!(before, snapshot(root));
}

#[test]
fn pending_names_equal_to_their_id_are_accepted_in_any_form() {
    let (nfc, nfd) = forms();
    for id in ["synthetic-001", &nfc, &nfd] {
        let tmp = fixture();
        let root = tmp.path();
        place(root, id, id);
        receipt(root, id);
        let json = check(achan(root).args(["doctor", "--json"]).output().unwrap(), 0);
        let doc: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc["counts"]["pending"], 1);
        assert!(doc.get("pending").is_none());
    }
}

#[test]
fn pending_name_in_another_form_needs_the_same_directory() {
    let (nfc, nfd) = forms();
    for (id, name) in [(&nfc, &nfd), (&nfd, &nfc)] {
        let tmp = fixture();
        let root = tmp.path();
        imported_as(root, id, name);
        if cfg!(unix) && folds(root) {
            let before = snapshot(root);
            check(achan(root).args(["doctor", "--json"]).output().unwrap(), 0);
            assert!(import_file(root).contains("duplicate"));
            assert_eq!(before, snapshot(root));
        } else {
            held(root, 1, serde_json::json!({"id_mismatch":1}));
            import_refused(root);
        }
    }
}

#[test]
fn pending_names_that_normalize_alike_are_held_together() {
    let tmp = fixture();
    let root = tmp.path();
    if folds(root) {
        // This file system cannot hold both names. The rule itself is
        // covered by the unit test in achan-core.
        return;
    }
    let (nfc, nfd) = forms();
    for id in [&nfc, &nfd] {
        place(root, id, id);
        receipt(root, id);
    }
    held(root, 2, serde_json::json!({"name_collision":2}));
    import_refused(root);
}

#[test]
fn pending_holds_are_counted_by_cause() {
    let tmp = fixture();
    let root = tmp.path();
    for id in ["accepted-1", "accepted-2"] {
        place(root, id, id);
        receipt(root, id);
    }
    fs::create_dir(root.join(PENDING).join("orphan-1")).unwrap();
    held(root, 3, serde_json::json!({"missing_manifest":1}));

    place(root, "renamed-1", "other-1");
    receipt(root, "other-1");
    place(root, "unrecorded-1", "unrecorded-1");
    place(root, "broken-1", "broken-1");
    let broken = root.join(PENDING).join("broken-1/manifest.yaml");
    fs::write(broken, format!("[{SECRET},{BODY}")).unwrap();
    let mut total = 6;
    let mut reasons = serde_json::json!({
        "missing_manifest":1, "id_mismatch":1, "missing_receipt":1, "invalid_manifest":1,
    });
    held(root, total, reasons.clone());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let pending = root.join(PENDING);
        // Outside pending, and valid if the links were followed.
        let real = root.join("outside");
        fs::create_dir(&real).unwrap();
        fs::copy(
            pending.join("accepted-1/manifest.yaml"),
            real.join("manifest.yaml"),
        )
        .unwrap();
        symlink(&real, pending.join("linked-1")).unwrap();
        fs::create_dir(pending.join("linked-2")).unwrap();
        symlink(
            real.join("manifest.yaml"),
            pending.join("linked-2/manifest.yaml"),
        )
        .unwrap();
        total += 2;
        reasons["linked"] = 2.into();
        held(root, total, reasons);
    }
    import_refused(root);
}

#[test]
fn settled_item_in_another_unicode_form_is_still_a_duplicate() {
    let tmp = fixture();
    let root = tmp.path();
    let (nfc, _) = forms();
    let config = CONFIG.replace("{date}-{channel}", &nfc);
    assert_ne!(config, CONFIG);
    fs::write(root.join("workspace.config.yaml"), config).unwrap();
    assert!(import_file(root).contains("imported"));
    let pending = root.join(PENDING);
    let item = fs::read_dir(&pending).unwrap().next().unwrap().unwrap();
    let id = item.file_name().into_string().unwrap();
    assert!(id.starts_with(&nfc));

    // The manifest ID is the only evidence left: no receipt, key or digest.
    for (settled, outcome) in [(id.as_str(), "duplicate"), ("other-1", "imported")] {
        fs::remove_dir_all(root.join("inbox")).unwrap();
        fs::create_dir_all(&pending).unwrap();
        place(root, "moved", settled);
        let done = root.join("inbox/items/done");
        fs::create_dir_all(&done).unwrap();
        let name: String = id.nfd().collect();
        fs::rename(pending.join("moved"), done.join(name)).unwrap();
        assert!(import_file(root).contains(outcome), "{outcome}");
        let count = fs::read_dir(&pending).unwrap().count();
        assert_eq!(count, usize::from(outcome == "imported"));
    }
}

/// A link is held on its own and does not make a directory ambiguous.
#[cfg(unix)]
#[test]
fn link_named_like_a_pending_directory_holds_only_itself() {
    let tmp = fixture();
    let root = tmp.path();
    if folds(root) {
        return; // Both names are one entry here.
    }
    let (nfc, nfd) = forms();
    place(root, &nfc, &nfc);
    receipt(root, &nfc);
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(outside, root.join(PENDING).join(nfd)).unwrap();
    held(root, 2, serde_json::json!({"linked":1}));
    import_refused(root);
}
