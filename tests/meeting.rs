use achan_meeting::{Context, Decision, Error, Kind, MAX_BYTES, Review, Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
};
use tempfile::{TempDir, tempdir};

const BASE: &str = ".maru/meetings/source-reviews";
const ORIGINAL: &[u8] = include_bytes!("fixtures/meeting/original.txt");

fn workspace() -> TempDir {
    let tmp = tempdir().unwrap();
    fs::write(
        tmp.path().join("workspace.config.yaml"),
        include_bytes!("fixtures/workspace.config.yaml"),
    )
    .unwrap();
    tmp
}

fn legacy(root: &Path) -> String {
    let session = root.join(BASE).join("legacy");
    fs::create_dir_all(session.join("originals")).unwrap();
    fs::create_dir(session.join("revisions")).unwrap();
    fs::write(session.join("originals/note-1.txt"), ORIGINAL).unwrap();
    let data = include_bytes!("fixtures/meeting/state.json");
    fs::write(session.join("state.json"), data).unwrap();
    let version = serde_json::from_slice::<Value>(data).unwrap()["confirmedVersionId"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(
        session.join(format!("revisions/{version}.json")),
        include_bytes!("fixtures/meeting/version.json"),
    )
    .unwrap();
    fs::write(
        root.join(".maru/meetings/correction-examples.json"),
        include_bytes!("fixtures/meeting/correction-examples.json"),
    )
    .unwrap();
    version
}

fn tree(root: &Path) -> Vec<u8> {
    fn visit(root: &Path, h: &mut Sha256) {
        let mut children: Vec<PathBuf> = fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        children.sort();
        for p in children {
            h.update(p.file_name().unwrap().as_encoded_bytes());
            if p.is_dir() {
                h.update(b"dir");
                visit(&p, h);
            } else {
                h.update(Sha256::digest(fs::read(p).unwrap()));
            }
        }
        h.update(b"end");
    }
    let mut h = Sha256::new();
    visit(root, &mut h);
    h.finalize().to_vec()
}

fn run(root: &Path, args: &[&str], input: &[u8], ok: bool, json: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_achan"));
    cmd.current_dir(root)
        .arg("meeting")
        .args(args)
        .env("ACHAN_ACTOR", "human");
    if json {
        cmd.arg("--json");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !input.is_empty() {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(
            !text.contains("SYNTHETIC_") && !text.contains("Draft minutes"),
            "private output"
        );
    }
    assert_eq!(out.status.success(), ok, "{args:?}");
    if ok {
        assert!(out.stderr.is_empty());
        String::from_utf8(out.stdout).unwrap()
    } else {
        assert!(out.stdout.is_empty());
        String::from_utf8(out.stderr).unwrap()
    }
}

fn suggestion(revision: &str, hash: &str) -> Value {
    json!({"id":"change-1","sourceId":"note-1","before":"Draft","after":"Final",
        "baseRevision":revision,"baseTextHash":hash,"required":true,
        "reason":"SYNTHETIC_REASON","category":"clarity","evidence":"SYNTHETIC_EVIDENCE"})
}

#[test]
fn unchanged_legacy_session_versions_and_examples_are_byte_exact() {
    let tmp = workspace();
    let root = tmp.path();
    let version = legacy(root);
    let before = tree(root);
    for args in [
        vec!["list"],
        vec!["show", "legacy"],
        vec!["path", "legacy"],
        vec!["version", "legacy", &version],
        vec!["examples"],
    ] {
        for json in [true, false] {
            let text = run(root, &args, &[], true, json);
            if json {
                let value: Value = serde_json::from_str(&text).unwrap();
                match args[0] {
                    "list" => assert_eq!(value["sessions"][0]["id"], "legacy"),
                    "show" => assert_eq!(value["confirmed"], true),
                    "path" => assert_eq!(value["path"], format!("{BASE}/legacy/state.json")),
                    "examples" => assert_eq!(value["enabled"], 1),
                    _ => assert_eq!(value["contentHash"].as_str().unwrap().len(), 64),
                }
            }
            assert_eq!(tree(root), before);
        }
    }
}

#[test]
fn exact_byte_limit_and_one_over_on_both_input_paths() {
    for stdin in [false, true] {
        for len in [MAX_BYTES, MAX_BYTES + 1] {
            let tmp = workspace();
            let root = tmp.path();
            let mut bytes = "한".repeat(len / 3).into_bytes();
            bytes.resize(len, b'x');
            let file = if stdin { "-" } else { "source.md" };
            if !stdin {
                fs::write(root.join(file), &bytes).unwrap();
            }
            let before = tree(root);
            let out = run(
                root,
                &["import", file, "--kind", "transcript"],
                if stdin { &bytes } else { &[] },
                len == MAX_BYTES,
                true,
            );
            if len > MAX_BYTES {
                assert_eq!(tree(root), before);
                continue;
            }
            let meta: Value = serde_json::from_str(&out).unwrap();
            let id = meta["id"].as_str().unwrap();
            let source = meta["sources"][0]["id"].as_str().unwrap();
            let path = root.join(BASE).join(id);
            assert_eq!(
                fs::read(path.join(format!("originals/{source}.txt"))).unwrap(),
                bytes
            );
            let state: Value =
                serde_json::from_slice(&fs::read(path.join("state.json")).unwrap()).unwrap();
            assert_eq!(state["draft"]["sources"][0]["kind"], "transcript");
            let imported = tree(root);
            run(root, &["show", id], &[], true, true);
            assert_eq!(tree(root), imported);
        }
    }
}

#[test]
fn invalid_stale_or_agent_requests_leave_the_whole_workspace_unchanged() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    let before = tree(root);
    let hash = format!("{:x}", Sha256::digest(ORIGINAL));
    let mut forged = suggestion("rev-2", &hash);
    forged["status"] = "accepted".into();
    for bad in [
        suggestion("rev-1", &hash),
        suggestion("rev-2", "wrong"),
        forged,
    ] {
        run(
            root,
            &["suggest", "legacy"],
            bad.to_string().as_bytes(),
            false,
            true,
        );
        assert_eq!(tree(root), before);
    }
    for args in [
        vec!["decide", "legacy"],
        vec!["confirm", "legacy"],
        vec!["confirm", "legacy", "--human"],
        vec!["show", "../legacy"],
        vec!["show", "SYNTHETIC_SOURCE"],
    ] {
        run(root, &args, &[], false, false);
        assert_eq!(tree(root), before);
    }
    let input = suggestion("rev-2", &hash).to_string();
    let result = run(root, &["suggest", "legacy"], input.as_bytes(), true, true);
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap()["pending"],
        1
    );
    let after = tree(root);
    let err = run(root, &["suggest", "legacy"], input.as_bytes(), false, false);
    assert!(err.contains("review changed"), "{err}");
    let current = serde_json::from_str::<Value>(&result).unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    // Duplicate suggestion ID against the current revision is a request error.
    let duplicate = suggestion(&current, &hash).to_string();
    let err = run(
        root,
        &["suggest", "legacy"],
        duplicate.as_bytes(),
        false,
        false,
    );
    assert!(err.contains("invalid suggestion request"), "{err}");
    let mut missing = suggestion(&current, &hash);
    missing["before"] = "SYNTHETIC_ABSENT".into();
    let err = run(
        root,
        &["suggest", "legacy"],
        missing.to_string().as_bytes(),
        false,
        true,
    );
    assert!(err.contains("invalid suggestion request"), "{err}");
    assert_eq!(tree(root), after);
}

#[test]
fn concurrent_proposals_commit_only_one_revision() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    let start = Arc::new(Barrier::new(2));
    let workers: Vec<_> = (0..2)
        .map(|i| {
            let gate = start.clone();
            let store = Store::open(root).unwrap();
            let mut s = suggestion("rev-2", &format!("{:x}", Sha256::digest(ORIGINAL)));
            s["id"] = format!("proposal-{i}").into();
            thread::spawn(move || {
                gate.wait();
                store
                    .suggest("legacy", serde_json::from_value(s).unwrap())
                    .map(|m| m.pending)
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert!(results.contains(&Ok(1)) && results.contains(&Err(Error::Conflict)));
    let store = Store::open(root).unwrap();
    assert_eq!(store.show("legacy").unwrap().pending, 1);
}

#[test]
fn only_host_verified_review_can_apply_and_confirm() {
    let tmp = workspace();
    let root = tmp.path();
    let old_version = legacy(root);
    let store = Store::open(root).unwrap();
    let hash = format!("{:x}", Sha256::digest(ORIGINAL));
    let proposed = store
        .suggest(
            "legacy",
            serde_json::from_value(suggestion("rev-2", &hash)).unwrap(),
        )
        .unwrap();
    assert!(!proposed.confirmed);
    let accept = || Review::Decide {
        suggestion_id: "change-1".into(),
        decision: Decision::Accept,
    };
    let confirm = || Review::Confirm {
        participants_reviewed: true,
        note_reviewed: true,
    };
    let before = tree(root);
    for action in [accept(), confirm()] {
        assert!(matches!(
            store.review("legacy", &proposed.revision, action, Context::Agent),
            Err(Error::HumanOnly)
        ));
    }
    assert!(matches!(
        store.review(
            "legacy",
            &proposed.revision,
            accept(),
            Context::Human(&|_, _, _| false)
        ),
        Err(Error::HumanOnly)
    ));
    assert!(matches!(
        store.review(
            "legacy",
            &proposed.revision,
            confirm(),
            Context::Human(&|_, _, _| true)
        ),
        Err(Error::Unreviewed)
    ));
    assert_eq!(before, tree(root));
    let applied = store
        .review(
            "legacy",
            &proposed.revision,
            accept(),
            Context::Human(&|id, r, action| {
                id == "legacy" && r == proposed.revision && matches!(action, Review::Decide { .. })
            }),
        )
        .unwrap();
    assert_eq!(applied.pending, 0);
    let confirmed = store
        .review(
            "legacy",
            &applied.revision,
            confirm(),
            Context::Human(&|_, r, action| {
                r == applied.revision && matches!(action, Review::Confirm { .. })
            }),
        )
        .unwrap();
    assert!(confirmed.confirmed);
    assert_eq!(confirmed.versions, 2);
    let dir = root.join(BASE).join("legacy");
    assert_eq!(
        fs::read(dir.join("originals/note-1.txt")).unwrap(),
        ORIGINAL
    );
    assert_eq!(
        fs::read(dir.join(format!("revisions/{old_version}.json"))).unwrap(),
        include_bytes!("fixtures/meeting/version.json")
    );
    let state: Value = serde_json::from_slice(&fs::read(dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["future"]["keep"], true);
    assert_eq!(
        state["draft"]["sources"][0]["text"],
        "SYNTHETIC_SOURCE 회의\nFinal minutes."
    );
    assert_eq!(state["draft"]["suggestions"][0]["status"], "accepted");
    let current = state["confirmedVersionId"].as_str().unwrap();
    assert_eq!(
        store.version("legacy", current).unwrap(),
        state["versions"][1]["contentHash"]
    );
    let after = tree(root);
    assert!(
        store
            .review(
                "legacy",
                &applied.revision,
                confirm(),
                Context::Human(&|_, _, _| true)
            )
            .is_err()
    );
    assert_eq!(after, tree(root));
}

#[test]
fn modified_original_is_never_used_or_repaired() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    fs::write(
        root.join(BASE).join("legacy/originals/note-1.txt"),
        "SYNTHETIC_TAMPER",
    )
    .unwrap();
    let before = tree(root);
    run(root, &["show", "legacy"], &[], false, true);
    assert_eq!(tree(root), before);
}

#[cfg(unix)]
#[test]
fn managed_symlinks_and_outside_inputs_are_refused() {
    let tmp = workspace();
    let root = tmp.path();
    let outside = tempdir().unwrap();
    let file = outside.path().join("outside.txt");
    fs::write(&file, ORIGINAL).unwrap();
    let store = Store::open(root).unwrap();
    assert!(store.import_file(&file, Kind::Note).is_err());
    std::os::unix::fs::symlink(outside.path(), root.join(".maru")).unwrap();
    assert!(store.import(ORIGINAL, Kind::Note).is_err());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
}

#[test]
fn malformed_suggestion_and_tampered_checkpoint_are_private() {
    let tmp = workspace();
    let root = tmp.path();
    let version = legacy(root);
    let path = root
        .join(BASE)
        .join(format!("legacy/revisions/{version}.json"));
    let changed = fs::read_to_string(&path)
        .unwrap()
        .replace("Draft minutes", "SYNTHETIC_CHANGED");
    fs::write(path, changed).unwrap();
    let before = tree(root);
    run(root, &["version", "legacy", &version], &[], false, true);
    let err = run(
        root,
        &["suggest", "legacy"],
        b"{SYNTHETIC_BAD_REQUEST",
        false,
        false,
    );
    assert!(err.contains("invalid suggestion request"), "{err}");
    assert_eq!(tree(root), before);
}

fn damaged_siblings(root: &Path) {
    let base = root.join(BASE);
    fs::create_dir_all(base.join("SYNTHETIC_MISSING")).unwrap();
    fs::create_dir_all(base.join("malformed")).unwrap();
    fs::write(base.join("malformed/state.json"), "{SYNTHETIC_BAD").unwrap();
    let tampered = base.join("tampered");
    fs::create_dir_all(tampered.join("originals")).unwrap();
    let state = fs::read_to_string(base.join("legacy/state.json"))
        .unwrap()
        .replace("\"legacy\"", "\"tampered\"");
    fs::write(tampered.join("state.json"), state).unwrap();
    fs::write(tampered.join("originals/note-1.txt"), "SYNTHETIC_TAMPER").unwrap();
}

#[test]
fn listing_isolates_damaged_sessions_without_writing_or_disclosing() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    damaged_siblings(root);
    let before = tree(root);
    let out = run(root, &["list"], &[], true, true);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(value["sessions"][0]["id"], "legacy");
    assert_eq!(value["partial"], true);
    assert_eq!(value["unreadable"], 3);
    let human = run(root, &["list"], &[], true, false);
    assert!(human.contains("legacy") && human.contains("Unreadable sessions"));
    for text in [&out, &human] {
        assert!(!text.contains("tampered") && !text.contains("malformed"));
        assert!(!text.contains(root.to_str().unwrap()));
    }
    assert_eq!(tree(root), before);
    // A clean scan says so.
    let clean = workspace();
    legacy(clean.path());
    let value: Value =
        serde_json::from_str(&run(clean.path(), &["list"], &[], true, true)).unwrap();
    assert_eq!(
        (value["partial"].clone(), value["unreadable"].clone()),
        (json!(false), json!(0))
    );
}

#[test]
fn bad_roots_fail_with_root_guidance() {
    let missing = tempdir().unwrap();
    let err = run(missing.path(), &["list"], &[], false, true);
    assert!(err.contains("workspace unavailable"), "{err}");
    let tmp = workspace();
    let root = tmp.path();
    fs::create_dir_all(root.join(".maru/meetings")).unwrap();
    fs::write(root.join(BASE), "SYNTHETIC_FILE").unwrap();
    let before = tree(root);
    let err = run(root, &["list"], &[], false, false);
    assert!(!err.contains("workspace unavailable"));
    assert_eq!(tree(root), before);
}

#[test]
fn direct_reads_and_mutations_refuse_damaged_state_with_guidance() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    damaged_siblings(root);
    let before = tree(root);
    let hash = format!("{:x}", Sha256::digest(ORIGINAL));
    let input = suggestion("rev-2", &hash).to_string();
    for id in ["malformed", "SYNTHETIC_MISSING"] {
        let err = run(root, &["show", id], &[], false, true);
        assert!(err.contains("damaged session state"), "{err}");
        let err = run(root, &["suggest", id], input.as_bytes(), false, false);
        assert!(err.contains("damaged session state"), "{err}");
    }
    let err = run(root, &["show", "tampered"], &[], false, true);
    assert!(err.contains("damaged session state") || err.contains("original changed"));
    assert_eq!(tree(root), before);
}

#[test]
fn stale_write_preserves_competing_revision_and_original() {
    let tmp = workspace();
    let root = tmp.path();
    legacy(root);
    let store = Store::open(root).unwrap();
    let hash = format!("{:x}", Sha256::digest(ORIGINAL));
    let proposed = store
        .suggest(
            "legacy",
            serde_json::from_value(suggestion("rev-2", &hash)).unwrap(),
        )
        .unwrap();
    let state = root.join(BASE).join("legacy/state.json");
    // A writer that ignores the lock publishes before this review takes it.
    // review() refuses at its first load. The recheck inside save() is
    // covered by unit tests in achan-meeting.
    let competing = fs::read_to_string(&state)
        .unwrap()
        .replace(&proposed.revision, "competing-rev");
    let result = store.review(
        "legacy",
        &proposed.revision,
        Review::Decide {
            suggestion_id: "change-1".into(),
            decision: Decision::Accept,
        },
        Context::Human(&|_, _, _| {
            fs::write(&state, &competing).unwrap();
            true
        }),
    );
    assert_eq!(result.err(), Some(Error::Conflict));
    assert_eq!(fs::read_to_string(&state).unwrap(), competing);
    assert_eq!(
        fs::read(root.join(BASE).join("legacy/originals/note-1.txt")).unwrap(),
        ORIGINAL
    );
}
