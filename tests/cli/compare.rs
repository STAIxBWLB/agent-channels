use super::*;
use serde_json::json;

const PAGE: &str = "first.page.json";
const REFERENCE: &str = "first.reference.json";
const NEXT: &str = "overlap.page.json";
const NEXT_REF: &str = "overlap.reference.json";
const STATE: &str = ".achan-compare-state.json";
const MARKER: &str = ".achan-compare";

fn isolated() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(MARKER), "achan-compare/v1\n").unwrap();
    fs::create_dir(root.path().join("assets")).unwrap();
    fs::write(
        root.path().join("assets/sample.txt"),
        include_bytes!("../fixtures/io/compare/assets/sample.txt"),
    )
    .unwrap();
    for (name, data) in [
        (PAGE, include_str!("../fixtures/io/compare/first.page.json")),
        (
            REFERENCE,
            include_str!("../fixtures/io/compare/first.reference.json"),
        ),
        (
            NEXT,
            include_str!("../fixtures/io/compare/overlap.page.json"),
        ),
        (
            NEXT_REF,
            include_str!("../fixtures/io/compare/overlap.reference.json"),
        ),
    ] {
        fs::write(root.path().join(name), data).unwrap();
    }
    root
}

fn command(root: &Path, page: &str, reference: &str) -> Command {
    let mut cmd = achan(root);
    cmd.arg("--workspace")
        .arg(root)
        .args(["compare", "--page", page, "--reference", reference]);
    cmd
}

fn run(root: &Path, page: &str, reference: &str, code: i32) -> Value {
    let output = command(root, page, reference)
        .arg("--json")
        .output()
        .unwrap();
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        for private in [
            "fixture-source",
            "fixture-alpha",
            "sample.txt",
            "11ccf532",
            "Fixture A",
        ] {
            assert!(!text.contains(private));
        }
    }
    serde_json::from_str(&check(output, code)).unwrap()
}

fn read(root: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(name)).unwrap()).unwrap()
}

fn write(root: &Path, name: &str, data: &Value) {
    fs::write(root.join(name), serde_json::to_vec(data).unwrap()).unwrap();
}

#[test]
fn reference_parity_replay_and_overlap_survive_restart() {
    let dir = isolated();
    let root = dir.path();
    let outside = tempfile::tempdir().unwrap();
    let before = snapshot(outside.path());
    // Keep the working directory, HOME and PATH away from the isolated copy.
    let output = command(root, PAGE, REFERENCE)
        .arg("--json")
        .current_dir(outside.path())
        .env("HOME", outside.path())
        .env("PATH", outside.path())
        .output()
        .unwrap();
    let first: Value = serde_json::from_str(&check(output, 0)).unwrap();
    assert_eq!(
        first["comparison"],
        json!({"messages":3,"added":3,"replay":false})
    );
    assert_eq!(snapshot(outside.path()), before);
    for (page, reference, total) in [(PAGE, REFERENCE, 3), (NEXT, NEXT_REF, 4)] {
        if page == NEXT {
            assert_eq!(run(root, page, reference, 0)["comparison"]["added"], 1);
        }
        let state = &read(root, STATE)["state"];
        let expected = read(root, reference);
        assert_eq!(state["index"], expected["index"]);
        let assets = state["assets"].as_object().unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets.values().next().unwrap(), &json!(b"fixture bytes"));
        assert_eq!(state["cursor"], expected["cursor"]);
        assert_eq!(state["receipts"].as_object().unwrap().len(), total);
        let mut cursor = serde_json::to_vec(&state["cursor"]).unwrap();
        cursor.push(b'\n');
        let ledger = Ledger::parse(&cursor, Log::Cursors).unwrap();
        assert_eq!(ledger.as_bytes(), &cursor);
        assert_eq!(ledger.rows(), &[expected["cursor"].clone()]);
        let before = snapshot(root);
        for (again, reference) in [(page, reference), (PAGE, REFERENCE)] {
            let replay = run(root, again, reference, 0);
            assert_eq!(replay["comparison"]["added"], 0);
            assert_eq!(replay["comparison"]["replay"], true);
            assert_eq!(snapshot(root), before);
        }
    }
}

#[test]
fn mismatches_by_item_and_field_never_log_evidence_or_commit() {
    let dir = isolated();
    let root = dir.path();
    let mut expected = read(root, REFERENCE);
    let row = &mut expected["index"]["surfaces"][0]["messages"][0];
    row["attachments"][0]["sha256"] = json!(SECRET);
    row["text"] = json!(SECRET);
    row[SECRET] = json!(BODY);
    expected["cursor"]["surfaces"][1]["seen"] = json!(99);
    write(root, REFERENCE, &expected);
    let before = snapshot(root);
    let failure = &run(root, PAGE, REFERENCE, 1)["failure"];
    assert_eq!(failure["error"], "mismatch");
    let rows = failure["differences"].as_array().unwrap();
    for field in ["text", "attachments", "unexpected_field", "seen"] {
        assert!(rows.iter().any(|d| d["field"] == field));
    }
    for row in rows {
        let item = row["item"].as_str().unwrap();
        assert!(item.len() == 64 && item.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    assert_eq!(rows[0]["item"], rows[1]["item"]);
    assert_ne!(rows[0]["item"], rows.last().unwrap()["item"]);
    let human = check(command(root, PAGE, REFERENCE).output().unwrap(), 1);
    assert!(human.contains("attachments") && human.contains("text"));
    assert_eq!(snapshot(root), before);
}

#[test]
fn ordering_and_missing_fields_are_part_of_the_reference() {
    let dir = isolated();
    let root = dir.path();
    let mut page = read(root, PAGE);
    page["envelopes"].as_array_mut().unwrap().reverse();
    write(root, PAGE, &page);
    run(root, PAGE, REFERENCE, 0);
    for pointer in [
        "/index/surfaces",
        "/index/surfaces/0/messages",
        "/cursor/surfaces",
    ] {
        let mut changed = read(root, REFERENCE);
        changed
            .pointer_mut(pointer)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .reverse();
        write(root, "changed", &changed);
        let before = snapshot(root);
        let failure = &run(root, PAGE, "changed", 1)["failure"];
        assert_eq!(failure["error"], "mismatch");
        assert!(
            failure["differences"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["field"] == "id")
        );
        assert_eq!(snapshot(root), before);
    }
    let mut changed = read(root, REFERENCE);
    changed["index"]["surfaces"][0]["messages"][0]
        .as_object_mut()
        .unwrap()
        .remove("reply_to");
    write(root, "changed", &changed);
    assert_eq!(
        run(root, PAGE, "changed", 1)["failure"]["differences"][0]["field"],
        "reply_to"
    );
}

#[test]
fn refuse_unknown_stale_page_conflicting_receipt_and_corrupt_checkpoint() {
    let dir = isolated();
    let root = dir.path();
    run(root, NEXT, NEXT_REF, 0);
    let before = snapshot(root);
    assert_eq!(run(root, PAGE, REFERENCE, 1)["failure"]["error"], "stale");
    assert_eq!(snapshot(root), before);

    let dir = isolated();
    let root = dir.path();
    run(root, PAGE, REFERENCE, 0);
    let mut next = read(root, NEXT);
    next["envelopes"][0]["message"]["text"] = json!(SECRET);
    write(root, NEXT, &next);
    let mut expected = read(root, NEXT_REF);
    expected["index"]["surfaces"][0]["messages"][0]["text"] = json!(SECRET);
    write(root, NEXT_REF, &expected);
    let before = snapshot(root);
    assert_eq!(run(root, NEXT, NEXT_REF, 1)["failure"]["error"], "conflict");
    assert_eq!(snapshot(root), before);

    let mut state = read(root, STATE);
    state["state"]["receipts"] = json!({});
    write(root, STATE, &state);
    let before = snapshot(root);
    assert_eq!(
        run(root, PAGE, REFERENCE, 1)["failure"]["error"],
        "invalid_state"
    );
    assert_eq!(snapshot(root), before);
}

#[test]
fn concurrent_identical_runs_record_each_identity_once() {
    let dir = isolated();
    let root = dir.path();
    let mut children = Vec::new();
    for _ in 0..2 {
        let mut cmd = command(root, PAGE, REFERENCE);
        children.push(
            cmd.arg("--json")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut added = Vec::new();
    for child in children {
        let result: Value =
            serde_json::from_str(&check(child.wait_with_output().unwrap(), 0)).unwrap();
        added.push(result["comparison"]["added"].as_u64().unwrap());
    }
    added.sort();
    assert_eq!(added, [0, 3]);
    assert_eq!(
        read(root, STATE)["state"]["receipts"]
            .as_object()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn files_rechecked_on_replay_and_confined_to_assets() {
    let dir = isolated();
    let root = dir.path();
    run(root, PAGE, REFERENCE, 0);
    fs::write(root.join("assets/sample.txt"), b"changed bytes").unwrap();
    let before = snapshot(root);
    let failure = &run(root, PAGE, REFERENCE, 1)["failure"];
    assert_eq!(failure["error"], "mismatch");
    assert_eq!(failure["differences"][0]["field"], "attachments");
    assert_eq!(snapshot(root), before);

    let mut next = read(root, NEXT);
    let mut expected = read(root, NEXT_REF);
    next["envelopes"][0]["message"]["attachments"][0]["name"] = json!("../SYNTHETIC_SECRET");
    expected["index"]["surfaces"][0]["messages"][0]["attachments"][0]["name"] =
        json!("../SYNTHETIC_SECRET");
    write(root, NEXT, &next);
    write(root, NEXT_REF, &expected);
    let before = snapshot(root);
    assert_eq!(
        run(root, NEXT, NEXT_REF, 1)["failure"]["error"],
        "isolation"
    );
    assert_eq!(snapshot(root), before);
}

#[test]
fn require_marked_copy_relative_paths_and_only_the_recorded_source() {
    let dir = isolated();
    let root = dir.path();
    assert!(
        check(achan(root).args(["compare", "--help"]).output().unwrap(), 0)
            .contains(".achan-compare")
    );
    for path in [
        "../SYNTHETIC_SECRET",
        "/dev/null",
        ".achan-compare",
        "x:y",
        "file://host",
    ] {
        let before = snapshot(root);
        assert_eq!(
            run(root, path, REFERENCE, 1)["failure"]["error"],
            "isolation"
        );
        assert_eq!(run(root, PAGE, path, 1)["failure"]["error"], "isolation");
        assert_eq!(snapshot(root), before);
    }
    for key in ["provider", "scope", "schema", "relay_root"] {
        let mut bad = read(root, PAGE);
        bad[key] = json!(SECRET);
        write(root, "invalid", &bad);
        let before = snapshot(root);
        assert_eq!(
            run(root, "invalid", REFERENCE, 1)["failure"]["error"],
            "invalid_page"
        );
        assert_eq!(snapshot(root), before);
    }
    fs::remove_file(root.join(MARKER)).unwrap();
    let before = snapshot(root);
    assert_eq!(
        run(root, PAGE, REFERENCE, 1)["failure"]["error"],
        "isolation"
    );
    assert_eq!(snapshot(root), before);
}

#[cfg(unix)]
#[test]
fn reject_links_at_input_output_asset_and_marker() {
    use std::os::unix::fs::symlink;
    for file in [
        PAGE,
        REFERENCE,
        "assets",
        "assets/sample.txt",
        STATE,
        MARKER,
    ] {
        let dir = isolated();
        let root = dir.path();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join(SECRET);
        if file == STATE {
            fs::write(&target, BODY).unwrap();
        } else {
            fs::rename(root.join(file), &target).unwrap();
        }
        symlink(&target, root.join(file)).unwrap();
        let before = snapshot(outside.path());
        assert_eq!(
            run(root, PAGE, REFERENCE, 1)["failure"]["error"],
            "isolation"
        );
        assert_eq!(snapshot(outside.path()), before);
        assert!(root.join(file).is_symlink());
    }
}

#[test]
fn expected_only_messages_have_their_own_opaque_identities() {
    use sha2::{Digest, Sha256};
    let dir = isolated();
    let root = dir.path();
    let mut expected = read(root, REFERENCE);
    let messages = expected["index"]["surfaces"][0]["messages"]
        .as_array_mut()
        .unwrap();
    let mut extra = messages[0].clone();
    extra["id"] = json!(SECRET);
    messages.insert(0, extra);
    write(root, REFERENCE, &expected);
    let before = snapshot(root);
    let failure = &run(root, PAGE, REFERENCE, 1)["failure"];
    let identity = serde_json::to_vec(&("kakao", "fixture", "fixture-alpha", SECRET)).unwrap();
    let handle = format!("{:x}", Sha256::digest(identity));
    assert!(
        failure["differences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["item"] == handle && row["field"] == "messages")
    );
    assert_eq!(snapshot(root), before);
}
