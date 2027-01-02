use super::*;

fn import_pair(ws: &Workspace, drop: &Path) -> Result<Outcome> {
    ws.import_files(
        request(&drop.join("primary.txt")),
        &[("attachment".into(), drop.join("support.txt"))],
    )
}

fn stage(ws: &Workspace, drop: &Path) -> PathBuf {
    fs::write(drop.join("primary.txt"), "primary").unwrap();
    fs::write(drop.join("support.txt"), "support").unwrap();
    assert_eq!(import_pair(ws, drop), Ok(Outcome::Imported));
    let (_, _, items) = ws.read(true).unwrap();
    assert_eq!(items[0].field("status"), "pending");
    ws.pending.join(items[0].field("id"))
}

fn replay(parent: &str, suffix: &str) {
    let (root, ws, drop) = fixture();
    let item = stage(&ws, &drop);
    let target = root.path().join(parent);
    fs::create_dir_all(&target).unwrap();
    let id = item.file_name().unwrap().to_str().unwrap();
    let moved = target.join(format!("{id}{suffix}"));
    fs::rename(&item, &moved).unwrap();
    let before = fs::read(&ws.receipts).unwrap();
    let manifest = fs::read(moved.join(&ws.manifest)).unwrap();
    let report = ws.scan_drops(None, false).unwrap();
    assert_eq!(
        (
            &report["channels"][0]["count"],
            import_pair(&ws, &drop),
            ws.import(request(&drop.join("support.txt"))),
        ),
        (&json!(0), Ok(Outcome::Duplicate), Ok(Outcome::Duplicate)),
    );
    assert!(ws.read(true).unwrap().2.is_empty());
    assert_eq!(fs::read(&ws.receipts).unwrap(), before);
    assert_eq!(fs::read(moved.join(&ws.manifest)).unwrap(), manifest);
}

#[test]
fn direct_rejection_matches_configured_rejection() {
    replay("inbox/items/rejected", "");
    replay("rejected", "");
}

#[test]
fn channel_rejection_matches_the_pair_and_its_supporting_file() {
    replay("rejected/stream", "");
}

#[test]
fn nested_inbox_reads_its_sibling_and_counts_shared_terminal_folders_once() {
    let root = crate::linkless_tempdir();
    fs::write(
        root.path().join("workspace.config.yaml"),
        r#"inbox:
  root: nested/inbox
  paths: {failed: items/archive, done: items/archive}
  channels:
    stream: {provider: fixture, kind: bundle, drop_paths: [drop/stream]}
"#,
    )
    .unwrap();
    let ws = Workspace::load_unlinked(root.path()).unwrap();
    let drop = ws.root.join("drop/stream");
    fs::create_dir_all(&drop).unwrap();
    let item = stage(&ws, &drop);
    let rejected = root.path().join("nested/rejected/stream");
    fs::create_dir_all(&rejected).unwrap();
    fs::rename(&item, rejected.join(item.file_name().unwrap())).unwrap();
    fs::create_dir_all(ws.terminal[0].join("missing")).unwrap();
    let report = ws.scan_drops(None, false).unwrap();
    assert_eq!(report["channels"][0]["count"], 0);
    assert_eq!(report["evidence"]["missing_manifests"], 1);
    assert_eq!(import_pair(&ws, &drop), Ok(Outcome::Duplicate));
}

#[test]
fn copy_names_follow_the_terminal_lookup_rule_only_beside_the_inbox() {
    replay("rejected", "-copy");
    replay("rejected/stream", "-copy-2");
    let (root, ws, drop) = fixture();
    let item = stage(&ws, &drop);
    let id = item.file_name().unwrap().to_str().unwrap();
    for (parent, suffix) in [
        ("rejected", "-copy-"),
        ("rejected/stream", "-copy-x"),
        ("inbox/items/rejected", "-copy"),
    ] {
        let dir = root.path().join(parent);
        fs::create_dir_all(&dir).unwrap();
        let moved = dir.join(format!("{id}{suffix}"));
        fs::rename(&item, &moved).unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
        fs::rename(moved, &item).unwrap();
    }
}

#[test]
fn dotted_copy_names_only_match_at_the_last_dot_beside_the_inbox() {
    let (root, mut ws, drop) = fixture();
    ws.template = "group.mail.work-42".into();
    let item = stage(&ws, &drop);
    for (parent, name, valid) in [
        ("rejected", "group.mail-copy.work-42", true),
        ("rejected/stream", "group.mail-copy-2.work-42", true),
        ("rejected", "group.mail.work-42-copy", true),
        ("rejected", "group-copy.mail.work-42", false),
        ("rejected", "group.mail-copy-x.work-42", false),
        ("rejected", "group.mail-copy.other-42", false),
        ("inbox/items/rejected", "group.mail-copy.work-42", false),
    ] {
        let dir = root.path().join(parent);
        fs::create_dir_all(&dir).unwrap();
        let moved = dir.join(name);
        fs::rename(&item, &moved).unwrap();
        let count = &ws.scan_drops(None, false).unwrap()["channels"][0]["count"];
        if valid {
            assert_eq!(count, 0, "{name}");
            assert_eq!(import_pair(&ws, &drop), Ok(Outcome::Duplicate));
        } else {
            assert!(count.is_null(), "{name}");
        }
        fs::rename(moved, &item).unwrap();
    }
}

#[test]
fn foreign_sibling_manifests_are_not_inbox_evidence() {
    let (root, ws, drop) = fixture();
    let file = drop.join("new.txt");
    fs::write(&file, "new").unwrap();
    let baseline = ws.scan_drops(None, false).unwrap();
    let dir = root.path().join("rejected/stream/other");
    fs::create_dir_all(&dir).unwrap();
    let manifest = dir.join(&ws.manifest);
    let hash = file_hash(&file).unwrap();
    let foreign = format!("schema: other/v1\nid: other\nfiles: [{{sha256: {hash}}}]\n");
    for text in [foreign.as_str(), "note: unrelated", "[one, two]", "  "] {
        fs::write(&manifest, text).unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap(), baseline);
        assert!(!ws.settled("other", |_| Ok(true)).unwrap());
    }
    fs::write(&manifest, "schema: inbox-item/v1\nid: other").unwrap();
    assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
    fs::write(&manifest, "[").unwrap();
    assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
    assert!(matches!(ws.check_terminal(), Err(Error::Terminal { .. })));
    fs::write(&manifest, foreign).unwrap();
    assert_eq!(ws.import(request(&file)), Ok(Outcome::Imported));
    fs::create_dir_all(&ws.terminal[3]).unwrap();
    fs::rename(dir, ws.terminal[3].join("other")).unwrap();
    assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
}

#[test]
fn missing_location_loose_files_and_unrelated_folders_add_no_evidence() {
    let (root, ws, drop) = fixture();
    let rejected = root.path().join("rejected");
    let item = stage(&ws, &drop);
    let id = item.file_name().unwrap().to_str().unwrap();
    let aside = root.path().join("aside");
    fs::rename(&item, &aside).unwrap();
    let baseline = ws.scan_drops(None, false).unwrap();
    assert_eq!(baseline["channels"][0]["count"], 2);
    ws.check_terminal().unwrap();
    assert!(!rejected.exists());
    for dir in [&rejected, &rejected.join("stream")] {
        fs::create_dir_all(dir.join("unrelated")).unwrap();
        fs::write(dir.join("loose.txt"), "primary").unwrap();
        let orphan = dir.join(id);
        fs::create_dir(&orphan).unwrap();
        assert!(!ws.settled(id, |_| Ok(false)).unwrap());
        fs::remove_dir(orphan).unwrap();
    }
    let unknown = rejected.join("other/item");
    fs::create_dir_all(&unknown).unwrap();
    fs::write(unknown.join(&ws.manifest), "[").unwrap();
    let deep = rejected.join("stream/unrelated/item");
    fs::create_dir(&deep).unwrap();
    fs::write(deep.join(&ws.manifest), "[").unwrap();
    ws.check_terminal().unwrap();
    assert_eq!(ws.scan_drops(None, false).unwrap(), baseline);
    fs::rename(aside, rejected.join(id)).unwrap();
    let report = ws.scan_drops(None, false).unwrap();
    assert_eq!(report["channels"][0]["count"], 0);
    assert_eq!(report["evidence"], baseline["evidence"]);
}

#[test]
fn cleanup_ignores_rejections_even_when_their_manifests_are_unreadable() {
    let (root, ws, drop) = fixture();
    let item = stage(&ws, &drop);
    let aside = root.path().join("aside");
    fs::rename(&item, &aside).unwrap();
    let preview = ws.cleanup(None).unwrap();
    assert_eq!(preview["count"], 0);
    let dir = root.path().join("rejected/stream");
    fs::create_dir_all(&dir).unwrap();
    let moved = dir.join(item.file_name().unwrap());
    fs::rename(aside, &moved).unwrap();
    assert_eq!(ws.cleanup(None).unwrap(), preview);
    let manifest = moved.join(&ws.manifest);
    let mut doc: serde_norway::Value =
        serde_norway::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    doc["status"] = "rejected".into();
    fs::write(&manifest, serde_norway::to_string(&doc).unwrap()).unwrap();
    assert_eq!(ws.cleanup(None).unwrap(), preview);
    assert_eq!(
        ws.scan_drops(None, false).unwrap()["channels"][0]["count"],
        0
    );
    fs::remove_file(&manifest).unwrap();
    fs::create_dir(&manifest).unwrap();
    assert_eq!(ws.cleanup(None).unwrap(), preview);
    assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
    assert!(matches!(ws.check_terminal(), Err(Error::Terminal { .. })));
}

#[cfg(unix)]
#[test]
fn links_block_scan_and_import_with_inbox_relative_paths() {
    for link in [
        "rejected",
        "rejected/stream",
        "rejected/stream/item",
        "rejected/stream/item/manifest.yaml",
    ] {
        let (root, ws, drop) = fixture();
        let file = drop.join("new.txt");
        fs::write(&file, "new").unwrap();
        let path = root.path().join(link);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.path().join("absent"), &path).unwrap();
        let expected = format!("../{}", link.trim_end_matches("/manifest.yaml"));
        assert!(
            matches!(ws.import(request(&file)), Err(Error::Terminal { path, .. }) if path == expected)
        );
        assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
        assert!(ws.cleanup(None).is_ok());
    }
}
