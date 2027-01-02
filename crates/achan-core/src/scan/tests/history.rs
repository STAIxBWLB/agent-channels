use super::*;

fn record(id: &str, files: &str) -> String {
    format!(
        "schema: inbox-item/v1\nid: {id}\nstatus: pending\nkind: bundle\nchannel: stream\nprovider: fixture\nreceived_at: stamp\ndedupe_key: fixture\nfiles: {files}\n"
    )
}

#[test]
fn mixed_history_counts_only_unlinked_files_and_cannot_authorize_cleanup() {
    let (_root, ws, drop) = fixture();
    let item = ws.pending.join("live");
    fs::create_dir_all(item.join("raw/attachments")).unwrap();
    fs::write(item.join("raw/messages.jsonl"), "chat").unwrap();
    for data in ["chat", "linked", "archived", "new"] {
        fs::write(drop.join(data), data).unwrap();
    }
    let linked = file_hash(&drop.join("linked")).unwrap();
    let archived = file_hash(&drop.join("archived")).unwrap();
    let new = file_hash(&drop.join("new")).unwrap();
    let doc = record(
        "live",
        &format!(
            "\n- {{path: raw/messages.jsonl, role: primary, sha256: '-'}}\n- {{path: raw/attachments/a, role: attachment, sha256: {linked}}}"
        ),
    );
    fs::write(item.join(&ws.manifest), &doc).unwrap();
    let done = &ws.terminal[0];
    for name in ["empty", "missing", "old", "partial"] {
        fs::create_dir_all(done.join(name)).unwrap();
    }
    fs::write(done.join("empty/manifest.yaml"), "").unwrap();
    fs::write(done.join("old/manifest.yaml"), format!(
        "schema: inbox-item/v1\nchannel: stream\nkind: file\nreceived: stamp\nfiles: [{{name: label, sha256: {archived}}}]"
    )).unwrap();
    fs::write(done.join("partial/manifest.yaml"), record("partial", &format!(
        "[raw/gone, {{filed: elsewhere, sha256: '{}'}}, {{path: raw/missing, sha256: '-'}}]", &new[..16]
    )).replace("dedupe_key: fixture\n", "")).unwrap();
    let report = ws.scan_drops(None, false).unwrap();
    assert_eq!(report["channels"][0]["count"], 1);
    assert_eq!(
        report["evidence"],
        json!({
            "missing_manifests": 1, "empty_manifests": 1, "partial_manifests": 2,
            "hashed_raw_files": 1, "unverified_files": 3
        })
    );
    assert!(!report.to_string().contains(&linked));
    assert!(!ws.state.exists());
    assert!(ws.cleanup(None).is_err());
    assert_eq!(fs::read_to_string(item.join(&ws.manifest)).unwrap(), doc);
    assert_eq!(fs::read_to_string(drop.join("linked")).unwrap(), "linked");
}

#[test]
fn unsupported_or_unreadable_active_records_keep_counts_unknown() {
    let (_root, ws, _drop) = fixture();
    let item = ws.pending.join("live");
    fs::create_dir_all(&item).unwrap();
    let path = item.join(&ws.manifest);
    let check = || {
        let report = ws.scan_drops(None, false).unwrap();
        assert!(report["channels"][0]["count"].is_null());
        assert!(report["evidence"].is_null());
    };
    check();
    for doc in [
        String::new(),
        record("live", "[{path: raw/no-file, sha256: '-'}]"),
        record(
            "live",
            "[{path: raw/messages.jsonl, role: primary, sha256: '-'}]",
        ),
        record("live", "[{path: raw/sub/../../outside, sha256: '-'}]"),
        record("live", "[raw/missing]"),
        record("live", "[]").replace("dedupe_key: fixture\n", ""),
    ] {
        fs::write(&path, doc).unwrap();
        check();
    }
}

#[cfg(unix)]
#[test]
fn history_cannot_follow_a_link_or_supply_a_hash_for_an_unsafe_path() {
    let (_root, ws, drop) = fixture();
    let item = ws.terminal[0].join("old");
    fs::create_dir_all(&item).unwrap();
    std::os::unix::fs::symlink(&drop, item.join("raw")).unwrap();
    fs::write(drop.join("copy"), "data").unwrap();
    let hash = file_hash(&drop.join("copy")).unwrap();
    let path = item.join(&ws.manifest);
    for entry in [
        "{path: raw/copy, sha256: '-'}".to_owned(),
        format!("{{path: raw/copy, sha256: {hash}}}"),
        format!("{{filed: ../copy, sha256: {hash}}}"),
        "{path: obsolete, sha256: bogus}".to_owned(),
    ] {
        fs::write(&path, record("old", &format!("[{entry}]"))).unwrap();
        assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
    }
    fs::write(&path, "[").unwrap();
    assert_eq!(ws.scan_drops(None, false).unwrap()["unavailable"], 1);
}

#[test]
fn large_legacy_raw_files_are_streamed_past_the_document_limit() {
    use std::io::Write;
    let (_root, ws, drop) = fixture();
    for (state, id, name, hash) in [
        (&ws.terminal[0], "old", "attachment", "null"),
        (&ws.pending, "live", "messages.jsonl", "'-'"),
    ] {
        let item = state.join(id);
        fs::create_dir_all(item.join("raw")).unwrap();
        let raw = item.join("raw").join(name);
        let mut f = fs::File::create(&raw).unwrap();
        f.write_all(id.as_bytes()).unwrap();
        f.set_len(DOCUMENT_LIMIT + 1).unwrap();
        std::mem::drop(f);
        fs::copy(&raw, drop.join(name)).unwrap();
        fs::write(
            item.join(&ws.manifest),
            record(
                id,
                &format!("[{{path: raw/{name}, role: primary, sha256: {hash}}}]"),
            ),
        )
        .unwrap();
    }
    let result = ws.scan_drops(None, false).unwrap();
    assert_eq!(result["evidence"]["hashed_raw_files"], 2);
    assert_eq!(result["channels"][0]["count"], 0);
}

#[test]
fn terminal_strings_are_raw_paths_but_directories_and_labels_are_gaps() {
    let (_root, ws, drop) = fixture();
    let item = ws.terminal[0].join("old");
    fs::create_dir_all(item.join("raw/attachments")).unwrap();
    for name in ["carried", "label"] {
        fs::write(item.join("raw").join(name), name).unwrap();
        fs::write(drop.join(name), name).unwrap();
    }
    fs::write(
        item.join(&ws.manifest),
        record(
            "old",
            "[raw/carried, {filed: raw/label}, {path: raw/attachments}, {path: raw/attachments/},
         {path: null, filed: raw/label}, {filed: null, name: raw/label}]",
        ),
    )
    .unwrap();
    let report = ws.scan_drops(None, false).unwrap();
    assert_eq!(report["channels"][0]["count"], 1);
    assert_eq!(report["evidence"]["unverified_files"], 5);
    assert_eq!(report["evidence"]["hashed_raw_files"], 1);
    assert!(ws.cleanup(None).is_err());
}
