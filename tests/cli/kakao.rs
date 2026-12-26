use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

const KAKAO_CONFIG: &str = include_str!("../fixtures/io/kakao/workspace.config.yaml");
const STATUS: &str = "bus/status/relay.json";
const CAPTURES: &str = "bus/media/captured.jsonl";
const FIRST: &str = "bus/messages/alpha/2026-01-10/114000-2a53a97b.json";
const REPEAT: &str = "bus/messages/alpha/2026-01-10/114000-7e9b4bcb.json";
const LONG: &str = "bus/messages/alpha/2026-01-10/114100-6ec51013.json";
const REFERENCE: &str = "kakao.reference.json";
const INDEX: &str = "inbox/auto/kakao/_index.json";
const STATE: &str = "inbox/_state/kakao.json";
const DIGEST: &str = "inbox/_state/sync-cursors.jsonl";
const RECEIPTS: &str = "inbox/_state/index.jsonl";
const PENDING: &str = "inbox/items/pending";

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
    let directory = Path::new(file).parent().unwrap();
    let day = directory.file_name().unwrap().to_str().unwrap();
    let key = json!(["kakao", "fixture", msg["room_slug"], day, msg["id"]]);
    format!("{:x}", Sha256::digest(key.to_string()))
}

fn run(root: &Path, args: &[&str], code: i32) -> Value {
    let mut cmd = achan(root);
    if !matches!(args[0], "doctor" | "io") {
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
    if args[0] != "io" {
        assert_eq!(result["ok"], code == 0);
    }
    result
}

fn collect(root: &Path) -> Value {
    run(root, &["collect"], 0)
}

fn refusal(root: &Path, args: &[&str], expected: &str) -> Value {
    let before = snapshot(root);
    let reply = run(root, args, 1);
    assert_eq!(snapshot(root), before);
    assert_eq!(reply["error"], expected);
    let advice = reply["advice"].as_str().unwrap().trim();
    assert!(!advice.is_empty() && advice != expected);
    reply
}

#[test]
fn replay_requires_a_registry_decision_before_any_write_and_grants_no_live_authority() {
    let dir = isolated();
    let root = dir.path();
    let config = root.join("workspace.config.yaml");
    let describe = ["io", "describe", "kakao"];
    let doctor = ["doctor", "--provider", "kakao"];
    for (yaml, state) in [
        (CONFIG.to_owned(), "missing_config"),
        (
            KAKAO_CONFIG.replace("enabled: true", "enabled: false"),
            "disabled",
        ),
        (KAKAO_CONFIG.replace("io-kakao", "io-mso"), "invalid_alias"),
        (
            KAKAO_CONFIG.replace("relay_root: bus", ""),
            "missing_config",
        ),
        (
            KAKAO_CONFIG.replace("message.scan", "message.send"),
            "not_declared",
        ),
        (KAKAO_CONFIG.to_owned(), "ready"),
    ] {
        fs::write(&config, yaml).unwrap();
        let before = snapshot(root);
        let ready = state == "ready";
        let desc = run(root, &describe, 0);
        let diag = run(root, &doctor, i32::from(!ready));
        assert_eq!(desc["replay"]["state"], state);
        assert_eq!(desc["replay"]["runnable"], ready);
        assert_eq!(diag["replay"], desc["replay"]);
        for view in [desc, diag] {
            assert_ne!(view["state"], "ready");
            for op in view["operations"].as_array().unwrap() {
                assert_eq!(op["runnable"], false);
                assert_eq!(op["authorized"], false);
            }
        }
        assert_eq!(snapshot(root), before);
        if ready {
            assert_eq!(collect(root)["added"], 4);
        } else {
            refusal(root, &["collect"], state);
            assert!(!root.join("inbox").exists());
        }
    }
}

#[test]
fn malformed_replay_registry_never_grants_readiness_or_creates_a_lock() {
    let dir = isolated();
    let root = dir.path();
    let original = read(root, "kakao.json");
    for (field, value) in [
        ("PRIVATE_UNKNOWN", json!(true)),
        ("priority", json!(42)),
        ("contexts", json!("PRIVATE_CONTEXT")),
        ("contexts", json!(["fixture", 42])),
        ("name", json!("  ")),
        ("name", json!(false)),
        ("name", json!("Fixture B")),
        ("enabled", json!("true")),
    ] {
        let mut config = original.clone();
        config["registry"][0][field] = value;
        write(root, "kakao.json", &config);
        let before = snapshot(root);
        let desc = run(root, &["io", "describe", "kakao"], 0);
        assert_eq!(desc["replay"]["runnable"], false, "{field}");
        let diag = refusal(root, &["doctor", "--provider", "kakao"], "invalid");
        assert_eq!(diag["replay"], desc["replay"]);
        refusal(root, &["collect"], "invalid");
        assert_eq!(snapshot(root), before);
        assert!(!root.join("inbox").exists());
    }
}

#[test]
fn stale_clock_and_selected_room_rebinding_preserve_committed_evidence() {
    let dir = isolated();
    let root = dir.path();
    assert_eq!(collect(root)["added"], 4);
    let original = read(root, "kakao.json");
    let mut earlier = original.clone();
    earlier["now"] = json!("2026-01-10T11:59:59+09:00");
    write(root, "kakao.json", &earlier);
    refusal(root, &["collect"], "stale");

    write(root, "kakao.json", &original);
    let file = "bus/rooms/rooms.json";
    let mut rooms = read(root, file);
    assert_eq!(rooms["rooms"][0]["slug"], "alpha");
    rooms["rooms"][0]["chat_id"] = json!("PRIVATE_REPLACEMENT");
    write(root, file, &rooms);
    refusal(root, &["collect"], "conflict");
}

#[test]
fn oversized_regular_inputs_report_the_limit_without_publishing() {
    for (file, action) in [
        ("kakao.json", "collect"),
        (FIRST, "collect"),
        (REFERENCE, "compare"),
    ] {
        let dir = isolated();
        let root = dir.path();
        let path = root.join(file);
        // Trailing whitespace keeps the original JSON valid at the first
        // byte beyond the single-file limit.
        let mut bytes = fs::read(&path).unwrap();
        bytes.resize(8 * 1024 * 1024 + 1, b' ');
        fs::write(path, bytes).unwrap();
        let before = snapshot(root);
        let reply = run(root, &[action], 1);
        assert_eq!(reply["error"], "invalid", "{file}");
        assert!(reply["advice"].as_str().unwrap().contains("8 MiB"));
        assert!(snapshot(root) == before, "workspace changed for {file}");
        assert!(!root.join("inbox").exists());
    }
}

#[test]
fn malformed_provider_config_refuses_before_lock_creation() {
    let dir = isolated();
    let root = dir.path();
    fs::write(
        root.join("workspace.config.yaml"),
        KAKAO_CONFIG.replace("enabled: true", "enabled: [yes]"),
    )
    .unwrap();
    for args in [
        &["doctor", "--provider", "kakao"][..],
        &["io", "describe", "kakao"],
    ] {
        assert_eq!(run(root, args, 1)["error"], "invalid_config");
    }
    refusal(root, &["collect"], "invalid_config");
    assert!(!root.join("inbox").exists());
}

#[test]
fn relay_health_distinguishes_schedule_freshness_and_registry_drift() {
    let dir = isolated();
    let root = dir.path();
    let health = || run(root, &["doctor", "--provider", "kakao"], 0)["relay"].clone();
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
    assert_eq!(report["selections"].as_array().unwrap().len(), 4);
    assert_eq!(report["captures"]["linked"], 1);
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
    refusal(root, &["compare"], "mismatch");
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
    row["message"]["text"] = json!(SECRET);
    write(root, REPEAT, &row);
    refusal(root, &["collect"], "conflict");
}

#[test]
fn a_dateless_capture_cannot_choose_between_days_even_during_a_sync_gap() {
    let dir = isolated();
    let root = dir.path();
    let today = handle(root, FIRST);
    let earlier = "bus/messages/alpha/2026-01-03/124000-2a53a97b.json";
    let mut message = read(root, FIRST);
    message["message"]["sent_at"] = json!("2026-01-03T12:40:00+09:00");
    // Only today's envelope advertises the filename. That cannot resolve
    // a manifest claim which supplies the same ID but no directory day.
    message["message"]["attachments"] = json!([]);
    fs::create_dir_all(root.join(earlier).parent().unwrap()).unwrap();
    write(root, earlier, &message);
    let old = handle(root, earlier);
    assert_ne!(today, old);
    let held = |expected| {
        let report = collect(root);
        assert_eq!(report["messages"], expected);
        assert_eq!(report["captures"]["ambiguous"], 1);
        assert_eq!(report["captures"]["linked"], 0);
        assert!(
            !report["selections"]
                .as_array()
                .unwrap()
                .contains(&json!(today))
        );
        assert!(read(root, STATE)["links"].get(&today).is_none());
        refusal(root, &["stage", &today], "unavailable");
        assert!(!root.join(RECEIPTS).exists());
    };
    held(5);
    fs::remove_file(root.join(earlier)).unwrap();
    held(4);
    let mut config = read(root, "kakao.json");
    config["now"] = json!("2026-01-11T12:00:00+09:00");
    write(root, "kakao.json", &config);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    assert!(read(root, STATE)["evidence"].get(&old).is_none());
    assert_eq!(run(root, &["stage", &today], 0)["outcome"], "staged");
    assert_eq!(run(root, &["stage", &today], 0)["outcome"], "replayed");
}

#[test]
fn a_previous_selection_does_not_bypass_the_current_provider_setting() {
    let dir = isolated();
    let root = dir.path();
    let id = handle(root, FIRST);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    fs::write(
        root.join("workspace.config.yaml"),
        KAKAO_CONFIG.replace("enabled: true", "enabled: false"),
    )
    .unwrap();
    refusal(root, &["stage", &id], "disabled");
    assert!(!root.join(RECEIPTS).exists());
}

#[test]
fn retry_manifest_tail_rewrites_and_delayed_file_without_unsafe_association() {
    let dir = isolated();
    let root = dir.path();
    let manifest = root.join(CAPTURES);
    let mut capture = read(root, CAPTURES);
    let id = handle(root, FIRST);
    let held = |key: &str, count: usize| {
        let report = collect(root);
        assert_eq!(report["captures"][key], count, "{key}");
        assert_eq!(report["captures"]["linked"], 0);
        let selections = report["selections"].as_array().unwrap();
        assert!(!selections.contains(&json!(id)));
    };
    fs::write(&manifest, format!("{{malformed}}\n{capture}")).unwrap();
    let partial = collect(root);
    assert_eq!(partial["captures"]["pending"], true);
    assert_eq!(partial["captures"]["linked"], 0);
    fs::write(&manifest, format!("{{malformed}}\n{capture}\n")).unwrap();
    let report = collect(root);
    assert_eq!(report["captures"]["malformed"], 1);
    assert_eq!(report["captures"]["linked"], 1);
    fs::write(&manifest, format!("{capture}\n{capture}\n")).unwrap();
    held("ambiguous", 2);
    for (field, value, key) in [
        ("adopted", json!(true), "inferred"),
        ("message_id", json!("missing"), "unmatched"),
        ("room_slug", json!("beta"), "unmatched"),
    ] {
        let mut changed = capture.clone();
        changed[field] = value;
        write(root, CAPTURES, &changed);
        held(key, 1);
    }
    let hash = capture.as_object_mut().unwrap().remove("sha256").unwrap();
    write(root, CAPTURES, &capture);
    held("unmatched", 1);
    write(root, "intake/verified.json", &json!({(id.clone()):hash}));
    let file = root.join("intake/sample.txt");
    let bytes = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    held("unmatched", 1);
    fs::write(&file, vec![b'x'; bytes.len()]).unwrap();
    held("unmatched", 1);
    fs::write(&file, &bytes).unwrap();
    let report = collect(root);
    assert_eq!(report["captures"]["linked"], 1);
    let stage = || run(root, &["stage", &id], 0)["outcome"].clone();
    assert_eq!(stage(), "staged");
    assert_eq!(stage(), "replayed");
    let pending = root.join(PENDING);
    let item = fs::read_dir(&pending).unwrap().next().unwrap().unwrap();
    assert_eq!(
        fs::read(item.path().join("raw/attachment.bin")).unwrap(),
        bytes
    );
    let done = root.join("inbox/items/done");
    fs::create_dir_all(&done).unwrap();
    fs::rename(item.path(), done.join(item.file_name())).unwrap();
    assert_eq!(collect(root)["added"], 0);
    assert_eq!(stage(), "replayed");
    assert!(snapshot(&pending).is_empty());
    let receipts = fs::read_to_string(root.join(RECEIPTS)).unwrap();
    assert_eq!(receipts.lines().count(), 1);
    // Terminal evidence alone must still prevent a new pending item.
    fs::remove_file(root.join(RECEIPTS)).unwrap();
    assert_eq!(stage(), "replayed");
    assert!(!root.join(RECEIPTS).exists());
    assert!(snapshot(&pending).is_empty());
}

#[test]
fn message_stage_requires_collection_of_both_the_message_and_its_file() {
    let dir = isolated();
    let root = dir.path();
    let needs_collect = |file| {
        let reply = refusal(root, &["stage", &handle(root, file)], "collection_required");
        assert!(reply["advice"].as_str().unwrap().contains("collect"));
        assert!(!root.join(RECEIPTS).exists());
    };
    needs_collect(REPEAT);
    needs_collect(FIRST);
    assert!(!root.join("inbox").exists());

    let file = root.join("intake/sample.txt");
    let bytes = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    assert_eq!(collect(root)["captures"]["unmatched"], 1);
    fs::write(file, bytes).unwrap();
    needs_collect(FIRST);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    assert_eq!(
        run(root, &["stage", &handle(root, FIRST)], 0)["outcome"],
        "staged"
    );
}

#[test]
fn selected_intake_preserves_storage_identity_and_ledger_refusals() {
    let dir = isolated();
    let root = dir.path();
    collect(root);
    let id = handle(root, REPEAT);
    let reject = |reason| {
        let reply = refusal(root, &["stage", &id], reason);
        assert_eq!(reply["reason"], reason);
        reply["advice"].as_str().unwrap().to_owned()
    };
    let mut advice = std::collections::BTreeSet::new();
    let invalid_manifest = "inbox/items/pending/broken/manifest.yaml";
    for (file, reason) in [
        (RECEIPTS, "invalid_receipt"),
        (DIGEST, "invalid_cursor"),
        (invalid_manifest, "invalid_manifest"),
    ] {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"PRIVATE_INVALID").unwrap();
        assert!(advice.insert(reject(reason)));
        fs::remove_file(file).unwrap();
    }
    // A broken terminal item is a manifest to repair as well.
    let terminal = root.join("inbox/items/done/PRIVATE_ITEM/manifest.yaml");
    fs::create_dir_all(terminal.parent().unwrap()).unwrap();
    fs::write(&terminal, b"note: PRIVATE_NOTE: broken\n").unwrap();
    assert!(!advice.insert(reject("invalid_manifest")));
    fs::remove_file(terminal).unwrap();
    fs::create_dir(root.join(RECEIPTS)).unwrap();
    assert!(advice.insert(reject("storage")));
    fs::remove_dir(root.join(RECEIPTS)).unwrap();
    let bytes = serde_json::to_vec(&read(root, REPEAT)).unwrap();
    write(
        root,
        RECEIPTS,
        &json!({"schema":"inbox-receipt/v1","event":"intake",
        "dedupe_key":format!("sha256:{:x}", Sha256::digest(bytes))}),
    );
    assert!(advice.insert(reject("ambiguous_identity")));
    let mut config = read(root, "kakao.json");
    config["channel"] = json!("PRIVATE_UNKNOWN");
    write(root, "kakao.json", &config);
    assert!(advice.insert(reject("invalid_channel")));
}

#[test]
fn a_nonportable_flat_name_does_not_interrupt_unrelated_collection() {
    for name in [".private", "trailing.", "padded ", "time:stamp"] {
        let dir = isolated();
        let root = dir.path();
        let mut claim = read(root, CAPTURES);
        claim["name"] = json!(name);
        write(root, CAPTURES, &claim);
        let report = collect(root);
        assert_eq!(report["captures"]["unmatched"], 1);
        assert_eq!(report["captures"]["linked"], 0);
        assert_eq!(report["messages"], 4);
        assert_eq!(report["selections"].as_array().unwrap().len(), 3);
        refusal(root, &["stage", &handle(root, FIRST)], "unavailable");
    }
}

#[test]
fn ambiguous_or_conflicting_claims_cannot_select_an_attachment() {
    for case in ["shared", "chat", "multiple", "hash"] {
        let dir = isolated();
        let root = dir.path();
        let mut capture = read(root, CAPTURES);
        let mut first = read(root, FIRST);
        let mut held = vec![handle(root, FIRST)];
        match case {
            "shared" => {
                let mut other = read(root, REPEAT);
                other["message"]["attachments"] = first["message"]["attachments"].clone();
                write(root, REPEAT, &other);
                let mut second = capture.clone();
                second["message_id"] = other["message"]["id"].clone();
                fs::write(root.join(CAPTURES), format!("{capture}\n{second}\n")).unwrap();
                held.push(handle(root, REPEAT));
            }
            "chat" => {
                capture["chat"] = json!("Fixture B");
                write(root, CAPTURES, &capture);
            }
            "multiple" => {
                first["message"]["attachments"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"file","name":"PRIVATE_OTHER.txt","path":null}));
                write(root, FIRST, &first);
            }
            "hash" => write(
                root,
                "intake/verified.json",
                &json!({(held[0].clone()):"0".repeat(64)}),
            ),
            _ => unreachable!(),
        }
        let report = collect(root);
        let reason = if case == "hash" {
            "unmatched"
        } else {
            "ambiguous"
        };
        assert_eq!(report["captures"][reason], held.len(), "{case}");
        assert_eq!(report["captures"]["linked"], 0);
        assert_eq!(report["messages"], 4);
        let selections = report["selections"].as_array().unwrap();
        assert_eq!(selections.len(), 4 - held.len());
        for id in held {
            assert!(!selections.contains(&json!(id)));
            assert!(read(root, STATE)["links"].get(&id).is_none());
            refusal(root, &["stage", &id], "unavailable");
        }
    }
}

fn kakao_text(root: &Path, args: &[&str], code: i32) -> String {
    let out = achan(root)
        .env("HOME", root)
        .env("PATH", root)
        .args(["io", "kakao"])
        .args(args)
        .output()
        .unwrap();
    let diagnostics = String::from_utf8_lossy(&out.stderr).into_owned();
    let rendered = check(out, code) + &diagnostics;
    for private in [
        "PRIVATE_",
        "manual.txt",
        "Fixture A",
        "sample.txt",
        root.to_str().unwrap(),
    ] {
        assert!(!rendered.contains(private), "private export output");
    }
    rendered.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn oversized_captures_hold_only_the_file_and_preserve_verified_evidence() {
    let dir = isolated();
    let root = dir.path();
    let id = handle(root, FIRST);
    let other = handle(root, REPEAT);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    let mut capture = read(root, CAPTURES);
    let file = root.join("intake/sample.txt");
    let original = fs::read(&file).unwrap();
    let large = 8 * 1024 * 1024 + 1;
    for (declared, actual) in [(large, 13), (large, large), (13, large)] {
        capture["size_bytes"] = json!(declared);
        write(root, CAPTURES, &capture);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(actual)
            .unwrap();
        let report = collect(root);
        assert_eq!(report["messages"], 4);
        assert_eq!(report["captures"]["linked"], 0);
        assert_eq!(report["captures"]["unmatched"], 1);
        assert_eq!(report["captures"]["oversized"], 1);
        let selections = report["selections"].as_array().unwrap();
        assert!(!selections.contains(&json!(id)));
        assert!(selections.contains(&json!(other)));
        assert_eq!(read(root, STATE)["links"][&id], capture["sha256"]);
    }
    assert_eq!(run(root, &["stage", &other], 0)["outcome"], "staged");
    assert!(kakao_text(root, &["collect"], 0).contains("Oversized captures 1"));
    fs::write(file, &original).unwrap();
    let restored = collect(root);
    assert_eq!(restored["captures"]["oversized"], 0);
    assert_eq!(restored["captures"]["linked"], 1);
    assert!(
        restored["selections"]
            .as_array()
            .unwrap()
            .contains(&json!(id))
    );
    assert_eq!(run(root, &["stage", &id], 0)["outcome"], "staged");
    let attachments: Vec<_> = fs::read_dir(root.join(PENDING))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("raw/attachment.bin"))
        .filter(|file| file.is_file())
        .map(|file| fs::read(file).unwrap())
        .collect();
    assert_eq!(attachments, [original]);
}

#[test]
fn export_stage_distinguishes_an_incomplete_scan_from_a_missing_export() {
    let dir = isolated();
    let root = dir.path();
    let listing = run(root, &["exports"], 0);
    let id = listing["selections"][0].as_str().unwrap();
    let stage = ["stage", id];
    fs::remove_file(root.join("exports/manual.txt")).unwrap();
    refusal(root, &stage, "unavailable");
    let held = root.join("exports/PRIVATE_HELD.txt");
    fs::File::create(&held)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let reply = run(root, &stage, 1);
    assert_eq!(reply["error"], "export_scan_incomplete");
    assert_eq!(reply["reason"], reply["error"]);
    let advice = reply["advice"].as_str().unwrap();
    assert!(
        advice.contains("held")
            && advice.contains("io kakao exports")
            && advice.contains("listed handle")
            && advice.contains("smaller")
            && advice.contains("copy")
    );

    let listing = kakao_text(root, &["exports"], 0);
    assert!(listing.contains("Exports held 1"));
    assert!(listing.contains("8 MiB") && listing.contains("32 MiB"));
    let guidance = kakao_text(root, &stage, 1);
    assert!(!guidance.contains(id));
    assert!(
        guidance.contains("io kakao exports")
            && guidance.contains("listed handle")
            && guidance.contains("smaller")
            && guidance.contains("copy")
    );
    assert!(!root.join("inbox").exists());
    // A smaller isolated copy can confirm which handles are available
    // without touching the oversized file in the original recording.
    let smaller = isolated();
    let copy = smaller.path();
    fs::write(copy.join("exports/manual.txt"), "PRIVATE_REPLACEMENT").unwrap();
    refusal(copy, &stage, "unavailable");
    let current = run(copy, &["exports"], 0);
    let listed = current["selections"][0].as_str().unwrap();
    assert_eq!(run(copy, &["stage", listed], 0)["outcome"], "staged");
    assert_eq!(fs::metadata(&held).unwrap().len(), 8 * 1024 * 1024 + 1);
    fs::remove_file(held).unwrap();
    refusal(root, &stage, "unavailable");
}

#[test]
fn export_scan_skips_a_budget_overflow_and_keeps_a_later_exact_fit() {
    let dir = isolated();
    let root = dir.path();
    let exports = root.join("exports");
    let bytes = fs::read(exports.join("manual.txt")).unwrap();
    let id = format!("export-{:x}", Sha256::digest(&bytes));
    let skipped = vec![b'x'; bytes.len() + 1];
    let miss = format!("export-{:x}", Sha256::digest(&skipped));
    fs::write(exports.join("4-PRIVATE_SKIP.txt"), skipped).unwrap();
    assert!(
        run(root, &["exports"], 0)["selections"]
            .as_array()
            .unwrap()
            .contains(&json!(miss))
    );
    // Sorted earlier files leave exactly enough of 32 MiB for manual.txt.
    let max = 8 * 1024 * 1024;
    for (i, size) in [max, max, max, max - bytes.len() as u64]
        .into_iter()
        .enumerate()
    {
        fs::File::create(exports.join(format!("{i}-PRIVATE_FILL.txt")))
            .unwrap()
            .set_len(size)
            .unwrap();
    }
    let result = run(root, &["exports"], 0);
    assert_eq!(result["exports_held"], 1);
    let selected = result["selections"].as_array().unwrap();
    assert!(!selected.contains(&json!(miss)));
    assert_eq!(
        run(root, &["stage", &miss], 1)["error"],
        "export_scan_incomplete"
    );
    assert!(selected.contains(&json!(id)));
    assert!(!root.join("inbox").exists());
    assert_eq!(run(root, &["stage", &id], 0)["outcome"], "staged");
    assert_eq!(
        fs::read_to_string(root.join(RECEIPTS))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn oversized_export_does_not_block_an_independent_manual_selection() {
    let dir = isolated();
    let root = dir.path();
    let bytes = fs::read(root.join("exports/manual.txt")).unwrap();
    let id = format!("export-{:x}", Sha256::digest(bytes));
    fs::File::create(root.join("exports/PRIVATE_LARGE.txt"))
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let listing = run(root, &["exports"], 0);
    assert_eq!(listing["exports_held"], 1);
    assert_eq!(listing["selections"], json!([id]));
    assert!(!root.join("inbox").exists());
    assert_eq!(run(root, &["stage", &id], 0)["outcome"], "staged");
}

#[test]
fn export_stage_rechecks_the_provider_before_creating_state_or_taking_a_lock() {
    let dir = isolated();
    let root = dir.path();
    let config = root.join("workspace.config.yaml");
    let listing = run(root, &["exports"], 0);
    let id = listing["selections"][0].as_str().unwrap();
    assert!(id.starts_with("export-"));
    for (yaml, expected) in [
        (CONFIG.to_owned(), "missing_config"),
        (
            KAKAO_CONFIG.replace("enabled: true", "enabled: false"),
            "disabled",
        ),
        (
            KAKAO_CONFIG.replace("message.scan", "message.send"),
            "not_declared",
        ),
    ] {
        fs::write(&config, yaml).unwrap();
        refusal(root, &["stage", id], expected);
        assert!(!root.join("inbox/_state/achan.lock").exists());
        assert!(!root.join("inbox/_state").exists());
    }
    fs::write(config, KAKAO_CONFIG).unwrap();
    assert_eq!(run(root, &["stage", id], 0)["outcome"], "staged");
}

#[test]
fn export_handles_follow_file_bytes_and_preserve_every_row() {
    let dir = isolated();
    let root = dir.path();
    let export = root.join("exports/manual.txt");
    let bytes = fs::read(&export).unwrap();
    let id = format!("export-{:x}", Sha256::digest(&bytes));
    fs::copy(&export, root.join("exports/PRIVATE_COPY.txt")).unwrap();
    let before = snapshot(root);
    assert_eq!(run(root, &["exports"], 0)["selections"], json!([id]));
    assert_eq!(snapshot(root), before);
    let stage = || run(root, &["stage", &id], 0)["outcome"].clone();
    assert_eq!(stage(), "staged");
    fs::remove_file(export).unwrap();
    assert_eq!(stage(), "replayed");
    let mut items = fs::read_dir(root.join(PENDING)).unwrap();
    let item = items.next().unwrap().unwrap();
    assert!(items.next().is_none());
    assert_eq!(fs::read(item.path().join("raw/export.txt")).unwrap(), bytes);
    let receipts = fs::read_to_string(root.join(RECEIPTS)).unwrap();
    assert_eq!(receipts.lines().count(), 1);
    assert!(!root.join(STATE).exists());
}

#[test]
fn refuses_unsafe_slugs_and_capture_names_before_publication() {
    let dir = isolated();
    let root = dir.path();
    let reject = || refusal(root, &["collect"], "isolation");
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
    let mut capture = read(root, CAPTURES);
    capture["name"] = json!("../PRIVATE_ESCAPE");
    write(root, CAPTURES, &capture);
    reject();
}

#[cfg(unix)]
#[test]
fn staging_rechecks_intake_links_even_after_a_verified_collection() {
    let dir = isolated();
    let root = dir.path();
    let id = handle(root, FIRST);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    let outside = tempfile::tempdir().unwrap();
    let file = root.join("intake/sample.txt");
    let external = outside.path().join("PRIVATE_FILE");
    fs::rename(&file, &external).unwrap();
    std::os::unix::fs::symlink(&external, &file).unwrap();
    let before = snapshot(outside.path());
    assert_eq!(run(root, &["stage", &id], 1)["reason"], "isolation");
    assert_eq!(snapshot(outside.path()), before);
    assert!(!root.join(RECEIPTS).exists());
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
    assert_eq!(report["captures"]["linked"], 0);
    let selected = handle(root, FIRST);
    assert_eq!(run(root, &["stage", &selected], 1)["reason"], "unavailable");
    assert!(!root.join(RECEIPTS).exists());
}

#[test]
fn a_rewritten_capture_cannot_replace_a_previously_verified_file() {
    let dir = isolated();
    let root = dir.path();
    let id = handle(root, FIRST);
    assert_eq!(collect(root)["captures"]["linked"], 1);
    let before = snapshot(&root.join("inbox"));
    let replacement = b"changed bytes";
    fs::write(root.join("intake/sample.txt"), replacement).unwrap();
    let mut capture = read(root, CAPTURES);
    capture["sha256"] = json!(format!("{:x}", Sha256::digest(replacement)));
    write(root, CAPTURES, &capture);
    assert_eq!(run(root, &["stage", &id], 1)["reason"], "conflict");
    assert_eq!(run(root, &["collect"], 1)["reason"], "conflict");
    assert_eq!(snapshot(&root.join("inbox")), before);
}

#[test]
fn matching_remote_metadata_without_local_bytes_cannot_be_staged() {
    let dir = isolated();
    let root = dir.path();
    let remote = root.join("PRIVATE_REMOTE");
    fs::rename(root.join("intake/sample.txt"), &remote).unwrap();
    let mut capture = read(root, CAPTURES);
    capture["saved_path"] = json!(remote);
    write(root, CAPTURES, &capture);
    let report = collect(root);
    assert_eq!(report["captures"]["unmatched"], 1);
    assert_eq!(
        run(root, &["stage", &handle(root, FIRST)], 1)["reason"],
        "unavailable"
    );
    assert!(!root.join(RECEIPTS).exists());
}

#[test]
fn rejects_index_and_checkpoint_aliases_before_creating_the_workspace_lock() {
    let dir = isolated();
    let root = dir.path();
    let check_config = |text: String| {
        assert_ne!(text, KAKAO_CONFIG);
        fs::write(root.join("workspace.config.yaml"), text).unwrap();
        refusal(root, &["collect"], "isolation");
    };
    for (key, value) in [
        ("cursors", "_state/kakao.json"),
        ("cursors", "_STATE/KAKAO.JSON"),
        ("cursors", "auto/kakao/_index.json"),
        ("done", "auto/kakao"),
        ("failed", "auto/kakao"),
        ("duplicate", "auto/kakao"),
        ("rejected", "auto/kakao"),
        ("done", "AUTO/Kakao/PRIVATE_CHILD"),
    ] {
        check_config(KAKAO_CONFIG.replace("  paths:", &format!("  paths:\n    {key}: {value}")));
    }
    for target in [
        "auto",
        "auto/kakao",
        "auto/kakao/PRIVATE_CHILD",
        "Auto/KAKAO",
    ] {
        check_config(KAKAO_CONFIG.replace("items/pending", target));
        for drop in ["drop/incoming", "drop/cloud"] {
            check_config(KAKAO_CONFIG.replace(drop, target));
        }
    }
    check_config(KAKAO_CONFIG.replace("drop/cloud", "./auto/kakao"));
    check_config(KAKAO_CONFIG.replace("drop/incoming", "drop/../auto/kakao"));
    // Shared string prefixes alone do not imply path-component overlap.
    fs::write(
        root.join("workspace.config.yaml"),
        KAKAO_CONFIG.replace("drop/cloud", "./auto/kakao-old"),
    )
    .unwrap();
    assert_eq!(collect(root)["added"], 4);
}

#[test]
fn invalid_room_registry_slugs_refuse_collection_without_writes() {
    let dir = isolated();
    let root = dir.path();
    let file = "bus/rooms/rooms.json";
    let mut rooms = read(root, file);
    for slug in ["../x", "ALPHA"] {
        rooms["rooms"][0]["slug"] = json!(slug);
        write(root, file, &rooms);
        let diag = refusal(root, &["doctor", "--provider", "kakao"], "unavailable");
        assert_eq!(diag["relay"]["rooms"], "invalid");
        assert_eq!(diag["replay"]["runnable"], false);
        let desc = run(root, &["io", "describe", "kakao"], 0);
        assert_eq!(diag["replay"], desc["replay"]);
        refusal(root, &["collect"], "unavailable");
    }
}

#[test]
fn comparing_never_claims_new_records_even_before_the_first_collection() {
    let dir = isolated();
    let root = dir.path();
    let compare_twice = || {
        let before = snapshot(root);
        for _ in 0..2 {
            let result = run(root, &["compare"], 0);
            assert_eq!(result["messages"], 4);
            assert_eq!(result["added"], 0);
            assert_eq!(snapshot(root), before);
        }
    };
    compare_twice();
    assert_eq!(collect(root)["added"], 4);
    compare_twice();
}

#[test]
fn invalid_copy_marker_preserves_doctor_metadata_and_redacts_advice() {
    let dir = isolated();
    let root = dir.path();
    let args = ["doctor", "--provider", "kakao"];
    let valid = run(root, &args, 0);
    assert_eq!(valid["relay"]["heartbeat"], "fresh");
    assert!(valid.get("error").is_none() && valid.get("advice").is_none());
    fs::write(root.join(".achan-kakao"), "PRIVATE_INVALID").unwrap();
    let refused = refusal(root, &args, "isolation");
    assert_eq!(refused["provider"], "kakao");
    assert!(refused.get("relay").is_none());
    for key in [
        "state",
        "sources",
        "inbox_channels",
        "managed_surfaces",
        "operations",
    ] {
        assert_eq!(refused.get(key).unwrap(), &valid[key], "{key}");
    }
}

#[test]
fn expired_directory_evidence_cannot_add_undated_rows_to_the_checked_index() {
    let dir = isolated();
    let root = dir.path();
    let config = read(root, "kakao.json");
    let mut earlier = config.clone();
    earlier["now"] = json!("2026-01-09T12:00:00+09:00");
    write(root, "kakao.json", &earlier);
    let old = "bus/messages/alpha/2026-01-02/120000-old.json";
    fs::create_dir_all(root.join(old).parent().unwrap()).unwrap();
    let mut row = read(root, REPEAT);
    row["message"]["id"] = json!("old-no-time");
    row["message"]["sent_at"] = Value::Null;
    // The directory date governs membership, independently of capture time.
    write(root, old, &row);
    assert_eq!(collect(root)["messages"], 1);
    let old_handle = handle(root, old);
    assert!(read(root, STATE)["evidence"].get(&old_handle).is_some());

    write(root, "kakao.json", &config);
    assert_eq!(run(root, &["compare"], 0)["messages"], 4);
    let current = collect(root);
    assert_eq!(current["messages"], 4);
    assert_eq!(current["added"], 4);
    let expected = read(root, REFERENCE);
    assert_eq!(read(root, INDEX), expected["index"]);
    let state = read(root, STATE);
    assert_eq!(state["cursor"], expected["cursor"]);
    assert!(state["evidence"].get(&old_handle).is_none());
}

#[test]
fn temporarily_incomplete_in_window_rows_keep_their_conflict_evidence() {
    let dir = isolated();
    let root = dir.path();
    let mut row = read(root, REPEAT);
    let id = handle(root, REPEAT);
    collect(root);
    fs::write(root.join(REPEAT), "{").unwrap();
    let partial = collect(root);
    assert_eq!(partial["incomplete"], 1);
    assert_eq!(partial["messages"], 3);
    assert_eq!(read(root, STATE)["evidence"][&id], row["message"]);
    row["message"]["text"] = json!("PRIVATE_CHANGE");
    write(root, REPEAT, &row);
    refusal(root, &["collect"], "conflict");
    assert_eq!(read(root, STATE)["evidence"][&id]["text"], BODY);
}

#[test]
fn checkpoint_limit_preserves_last_good_index_and_cursor() {
    let dir = isolated();
    let root = dir.path();
    collect(root);
    let before = read(root, STATE);
    let index = read(root, INDEX);
    // Use a single valid input just below the scan cap. Only the private
    // checkpoint overflows, as the extra evidence is absent from the index.
    let mut row = read(root, REPEAT);
    row["message"]["id"] = json!("large-private-evidence");
    row["message"]["extra"] = json!("");
    let overhead = row.to_string().len();
    row["message"]["extra"] = json!("a".repeat(8 * 1024 * 1024 - overhead - 1));
    fs::remove_file(root.join(FIRST)).unwrap();
    fs::remove_file(root.join(LONG)).unwrap();
    fs::remove_file(root.join("bus/messages/beta/2026-01-10/114200-dee7e2e5.json")).unwrap();
    write(root, REPEAT, &row);
    let response = run(root, &["collect"], 1);
    assert_eq!(response["error"], "checkpoint_limit");
    assert!(response["advice"].as_str().unwrap().contains("8 MiB"));
    assert_eq!(read(root, STATE), before);
    assert_eq!(read(root, INDEX), index);
}

#[test]
fn native_ids_are_scoped_to_the_room_and_directory_day() {
    let dir = isolated();
    let root = dir.path();
    let current = read(root, REPEAT);
    assert_eq!(collect(root)["added"], 4);

    let earlier = "bus/messages/alpha/2026-01-09/114000-7e9b4bcb.json";
    fs::create_dir_all(root.join(earlier).parent().unwrap()).unwrap();
    let mut previous = current.clone();
    previous["message"]["sent_at"] = json!("2026-01-09T11:40:00+09:00");
    write(root, earlier, &previous);
    let summary = collect(root);
    assert_eq!(summary["added"], 1);
    assert_eq!(summary["messages"], 5);
    let index = read(root, INDEX);
    assert_eq!(index["schema"], "chat-index/v1");
    let original = read(root, REFERENCE);
    assert_eq!(
        index["surfaces"][0]["dedupe_key"],
        original["index"]["surfaces"][0]["dedupe_key"]
    );
    let repeated: Vec<_> = index["surfaces"][0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["id"] == current["message"]["id"])
        .map(|m| &m["sent_at"])
        .collect();
    assert_eq!(
        repeated,
        [
            &previous["message"]["sent_at"],
            &current["message"]["sent_at"]
        ]
    );
    let evidence = &read(root, STATE)["evidence"];
    assert_eq!(evidence[handle(root, earlier)], previous["message"]);
    assert_eq!(evidence[handle(root, REPEAT)], current["message"]);
    assert_eq!(collect(root)["added"], 0);

    // A second filename or display time on the same day cannot split an ID.
    previous["message"]["sent_at"] = json!("2026-01-09T11:41:00+09:00");
    previous["message"]["text"] = json!("PRIVATE_OTHER");
    write(root, "bus/messages/alpha/2026-01-09/copy.json", &previous);
    refusal(root, &["collect"], "conflict");
}

#[test]
fn a_replacement_slug_can_retain_the_unselected_rooms_chat_id() {
    let dir = isolated();
    let root = dir.path();
    assert_eq!(collect(root)["messages"], 4);
    let file = "bus/rooms/rooms.json";
    let mut table = read(root, file);
    table["rooms"][0]["slug"] = json!("alpha-new");
    write(root, file, &table);
    let replacement = "bus/messages/alpha-new/2026-01-10/114000-7e9b4bcb.json";
    fs::create_dir_all(root.join(replacement).parent().unwrap()).unwrap();
    let mut row = read(root, REPEAT);
    row["message"]["room_slug"] = json!("alpha-new");
    write(root, replacement, &row);

    // The old directory remains on the bus but is no longer selected.
    assert_eq!(collect(root)["messages"], 2);
    let index = read(root, INDEX);
    assert_eq!(index["surfaces"][0]["slug"], "alpha-new");
    assert_eq!(index["surfaces"][0]["id"], "fixture-alpha");
    assert_eq!(
        index["surfaces"][0]["messages"][0]["id"],
        row["message"]["id"]
    );
    assert_eq!(collect(root)["added"], 0);
}

#[test]
fn staging_a_newly_identified_room_needs_collection_but_cannot_hide_a_conflict() {
    let dir = isolated();
    let root = dir.path();
    let record = "bus/messages/beta/2026-01-10/114200-dee7e2e5.json";
    let id = handle(root, record);
    let stage = ["stage", &id];
    collect(root);
    assert_eq!(read(root, STATE)["rooms"]["beta"], "beta");

    let file = "bus/rooms/rooms.json";
    let mut rooms = read(root, file);
    rooms["rooms"][1]["chat_id"] = json!("fixture-beta");
    write(root, file, &rooms);
    let original = read(root, record);
    let mut changed = original.clone();
    changed["message"]["text"] = json!("PRIVATE_CHANGE");
    write(root, record, &changed);
    refusal(root, &stage, "conflict");
    write(root, record, &original);
    let reply = refusal(root, &stage, "collection_required");
    assert!(
        reply["advice"]
            .as_str()
            .unwrap()
            .contains("io kakao collect")
    );
    assert!(!root.join(RECEIPTS).exists());
    assert_eq!(collect(root)["added"], 0);
    assert_eq!(read(root, STATE)["rooms"]["beta"], "fixture-beta");

    for replacement in [json!("PRIVATE_REPLACEMENT"), Value::Null] {
        rooms["rooms"][1]["chat_id"] = replacement;
        write(root, file, &rooms);
        refusal(root, &stage, "conflict");
        refusal(root, &["collect"], "conflict");
    }
    rooms["rooms"][1]["chat_id"] = json!("fixture-beta");
    write(root, file, &rooms);
    assert_eq!(run(root, &stage, 0)["outcome"], "staged");
}

#[test]
fn resolving_a_fallback_room_never_discards_other_rooms_conflict_evidence() {
    let dir = isolated();
    let root = dir.path();
    assert_eq!(collect(root)["messages"], 4);
    assert_eq!(read(root, INDEX)["surfaces"][1]["id"], "beta");
    let file = "bus/rooms/rooms.json";
    let mut table = read(root, file);
    table["rooms"][1]["chat_id"] = json!("fixture-beta");
    write(root, file, &table);
    let original = read(root, REPEAT);
    let mut changed = original.clone();
    changed["message"]["text"] = json!("PRIVATE_CONFLICT");
    write(root, REPEAT, &changed);
    refusal(root, &["collect"], "conflict");

    // Keep the binding edit in place and repair only the conflicting row.
    write(root, REPEAT, &original);
    assert_eq!(collect(root)["messages"], 4);
    assert_eq!(read(root, INDEX)["surfaces"][1]["id"], "fixture-beta");
    assert_eq!(collect(root)["added"], 0);
}
