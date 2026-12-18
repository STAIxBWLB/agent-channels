use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

const STATUS: &str = "bus/status/relay.json";
const FIRST: &str = "bus/messages/alpha/2026-01-10/114000-2a53a97b.json";
const REPEAT: &str = "bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json";
const LONG: &str = "bus/messages/alpha/2026-01-10/114100-6ec51013.json";
const REFERENCE: &str = "kakao.reference.json";
const INDEX: &str = "inbox/auto/kakao/_index.json";
const STATE: &str = "inbox/_state/kakao.json";
const DIGEST: &str = "inbox/_state/sync-cursors.jsonl";
const RECEIPTS: &str = "inbox/_state/index.jsonl";

fn isolated() -> TempDir {
    let dir = fixture();
    let root = dir.path();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/io/kakao");
    for (file, data) in snapshot(&source) {
        if file.is_file() {
            let target = root.join(file.strip_prefix(&source).unwrap());
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, data).unwrap();
        }
    }
    fs::write(root.join(".achan-kakao"), "achan-kakao/v1\n").unwrap();
    dir
}

fn read(root: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap()
}

fn write(root: &Path, file: &str, data: &Value) {
    fs::write(root.join(file), format!("{data}\n")).unwrap();
}

fn handle(root: &Path, file: &str) -> String {
    let msg = &read(root, file)["message"];
    let key = json!(["kakao", "fixture", msg["room_slug"], msg["id"]]);
    format!("{:x}", Sha256::digest(key.to_string()))
}

fn run(root: &Path, args: &[&str], code: i32) -> Value {
    let mut cmd = achan(root);
    if args[0] != "doctor" {
        cmd.args(["io", "kakao"]);
    }
    cmd.env("HOME", root).env("PATH", root);
    let out = cmd.args(args).arg("--json").output().unwrap();
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        let room = ["Fixture A", "fixture-alpha", "2a53a97b614805e7"];
        let paths = ["sample.txt", "manual.txt", "bus/messages", "PRIVATE_"];
        for marker in room.into_iter().chain(paths) {
            assert!(!text.contains(marker), "private Kakao output");
        }
    }
    let result: Value = serde_json::from_str(&check(out, code)).unwrap();
    assert_eq!(result["ok"], code == 0);
    result
}

fn collect(root: &Path) -> Value {
    run(root, &["collect"], 0)
}

#[test]
fn relay_health_distinguishes_schedule_freshness_and_registry_drift() {
    let dir = isolated();
    let root = dir.path();
    let health = || run(root, &["doctor", "--provider", "kakao"], 1)["relay"].clone();
    let before = snapshot(root);
    let first = health();
    assert_eq!(snapshot(root), before);
    assert_eq!(first["heartbeat"], "fresh");
    assert_eq!(first["ready"], true);
    assert_eq!(first["heartbeat_age_seconds"], 20);
    assert_eq!(first["collection_age_seconds"], 889);
    assert_eq!(first["schedule_due"], false);
    assert_eq!(first["selected"], 2);
    for key in ["missing", "ambiguous", "unregistered"] {
        assert_eq!(first[key], 1, "{key}");
    }
    let mut status = read(root, STATUS);
    status["state"] = json!("paused");
    status["kakao"]["ready"] = Value::Null;
    status["heartbeat_at"] = json!("2026-01-10T11:45:00+09:00");
    status["rooms_failing"] = json!([{"slug":"PRIVATE_ROOM","count":2}]);
    status["truncated_last_cycle"] = json!(3);
    write(root, STATUS, &status);
    let stale = health();
    assert_eq!(stale["heartbeat"], "stale");
    assert_eq!(stale["paused"], true);
    assert!(stale.get("ready").unwrap().is_null());
    assert_eq!(stale["failed_rooms"], 1);
    assert_eq!(stale["truncated"], 3);
    fs::remove_file(root.join(STATUS)).unwrap();
    assert_eq!(health()["heartbeat"], "missing");
}

#[test]
fn reference_parity_keeps_the_bus_and_digest_cursor_read_only() {
    let dir = isolated();
    let root = dir.path();
    let before = snapshot(root);
    assert_eq!(run(root, &["compare"], 0)["messages"], 4);
    assert_eq!(snapshot(root), before);
    let mut expected = read(root, REFERENCE);
    fs::create_dir_all(root.join("inbox/_state")).unwrap();
    let downstream =
        r#"{"schema":"sync-cursor/v1","channel":"incoming","last_run_at":"2026-01-01T00:00:00Z"}"#;
    fs::write(root.join(DIGEST), downstream).unwrap();
    let bus = root.join("bus");
    let original = snapshot(&bus);
    let report = collect(root);
    assert_eq!(report["added"], 4);
    assert_eq!(read(root, INDEX), expected["index"]);
    let state = read(root, STATE);
    assert_eq!(state["cursor"], expected["cursor"]);
    let long = &state["evidence"][handle(root, LONG)];
    assert_eq!(long["text_truncated"], true);
    assert_eq!(long["sent_at_estimated"], true);
    assert_eq!(long["id"], read(root, LONG)["message"]["id"]);
    assert_eq!(collect(root)["added"], 0);
    assert_eq!(snapshot(&bus), original);
    assert_eq!(fs::read_to_string(root.join(DIGEST)).unwrap(), downstream);
    assert!(!root.join(RECEIPTS).exists());
    expected["index"]["surfaces"][0]["messages"][0]["text"] = json!(SECRET);
    write(root, REFERENCE, &expected);
    let before = snapshot(root);
    assert_eq!(run(root, &["compare"], 1)["reason"], "mismatch");
    assert_eq!(snapshot(root), before);
}

#[test]
fn retry_a_late_same_minute_message_and_hold_conflicting_identity() {
    let dir = isolated();
    let root = dir.path();
    let mut row = read(root, REPEAT);
    fs::write(root.join(REPEAT), "{").unwrap();
    let partial = collect(root);
    assert_eq!(partial["added"], 3);
    assert_eq!(partial["incomplete"], 1);
    write(root, REPEAT, &row);
    assert_eq!(collect(root)["added"], 1);
    assert_eq!(read(root, INDEX), read(root, REFERENCE)["index"]);
    assert_eq!(collect(root)["added"], 0);
    let before = snapshot(&root.join("inbox"));
    row["message"]["text"] = json!(SECRET);
    write(root, REPEAT, &row);
    assert_eq!(run(root, &["collect"], 1)["reason"], "conflict");
    assert_eq!(snapshot(&root.join("inbox")), before);
}

#[test]
fn refuses_unsafe_slugs_before_publication() {
    let dir = isolated();
    let root = dir.path();
    let reject = || {
        let before = snapshot(root);
        assert_eq!(run(root, &["collect"], 1)["reason"], "isolation");
        assert_eq!(snapshot(root), before);
    };
    let marker = root.join(".achan-kakao");
    fs::write(&marker, "PRIVATE_INVALID").unwrap();
    reject();
    fs::write(&marker, "achan-kakao/v1\n").unwrap();
    let original = read(root, FIRST);
    let mut msg = original.clone();
    msg["message"]["room_slug"] = json!("../PRIVATE_ESCAPE");
    write(root, FIRST, &msg);
    reject();
    write(root, FIRST, &original);
}

#[test]
fn repeated_and_wrong_room_envelopes_cannot_create_an_extra_identity() {
    let dir = isolated();
    let root = dir.path();
    let source = root.join(FIRST);
    fs::copy(&source, source.with_file_name("000000-copy.json")).unwrap();
    let report = collect(root);
    assert_eq!(report["added"], 4);
    assert_eq!(report["messages"], 4);
    let rooms = "bus/rooms/rooms.json";
    let mut table = read(root, rooms);
    let duplicate = table["rooms"][0].clone();
    table["rooms"].as_array_mut().unwrap().push(duplicate);
    write(root, rooms, &table);
    let report = collect(root);
    assert_eq!(report["messages"], 1);
    assert!(!root.join(RECEIPTS).exists());
}
