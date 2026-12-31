use achan_core::{Ledger, Log, Manifest};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

#[path = "cli/classify.rs"]
mod classify;
#[path = "cli/compare.rs"]
mod compare;
#[path = "cli/io.rs"]
mod io;
#[path = "cli/item.rs"]
mod item;
#[path = "cli/kakao.rs"]
mod kakao;
#[path = "cli/mcp.rs"]
mod mcp;
#[path = "cli/outbox.rs"]
mod outbox;
#[path = "cli/pending.rs"]
mod pending;
#[path = "cli/read.rs"]
mod read;
#[path = "cli/relay.rs"]
mod relay;
#[path = "cli/request.rs"]
mod request;
#[path = "cli/rollback.rs"]
mod rollback;
#[path = "cli/skills.rs"]
mod skills;
#[path = "cli/tools.rs"]
mod tools;
#[path = "cli/transport.rs"]
mod transport;

#[path = "cli/delivery.rs"]
mod delivery;

const BODY: &str = "SYNTHETIC_BODY";
const NATIVE_ID: &str = "synthetic-id:0042";
const SECRET: &str = "SYNTHETIC_SECRET";
const CONFIG: &str = include_str!("fixtures/workspace.config.yaml");

fn fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("workspace.config.yaml"), CONFIG).unwrap();
    fs::write(root.path().join(SECRET), BODY).unwrap();
    root
}

fn achan(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_achan"));
    cmd.current_dir(root)
        .env("LC_ALL", "C")
        .env("COLUMNS", "80")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("NO_COLOR");
    cmd
}

fn check(out: Output, code: i32) -> String {
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(
            !text.contains(BODY) && !text.contains(SECRET) && !text.contains(NATIVE_ID),
            "sensitive output"
        );
    }
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    if code == 0 {
        assert!(out.stderr.is_empty());
    }
    String::from_utf8(out.stdout).unwrap()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            result.extend(snapshot(&path));
            result.insert(path, vec![]);
        } else {
            result.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    result
}

#[test]
fn version_without_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let out = achan(tmp.path()).arg("--version").output().unwrap();
    assert_eq!(
        check(out, 0),
        concat!("achan ", env!("CARGO_PKG_VERSION"), "\n")
    );
    assert!(snapshot(tmp.path()).is_empty());
}

#[test]
fn manifest_matches_suite_schema() {
    use sha2::{Digest, Sha256};

    let bytes = include_bytes!("fixtures/tool-manifest-v1.schema.json");
    assert_eq!(
        format!("{:x}", Sha256::digest(bytes)),
        "9a5fb8a1c8a01ff842f07d8c9c8678269e2a93c392dbc07939ce4d869733e632"
    );
    let schema: Value = serde_json::from_slice(bytes).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(!validator.is_valid(&serde_json::json!({"version":"invalid"})));

    let tmp = tempfile::tempdir().unwrap();
    for args in [
        &["manifest", "--json"][..],
        &[
            "--workspace",
            "missing",
            "--json",
            "manifest",
            "--color=always",
        ],
    ] {
        let text = check(achan(tmp.path()).args(args).output().unwrap(), 0);
        let value: Value = serde_json::from_str(&text).unwrap();
        validator.validate(&value).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "name":"achan", "version":env!("CARGO_PKG_VERSION"),
                "skills":["skills/achan-fetch","skills/achan-file","skills/achan-send","skills/achan-triage"],
                "consolePlugin":{"api":1,"path":"console/plugin.ts"},
                "mcp":{"server":"achan","tools":[
                    {"name":"achan_status","readOnly":true},
                    {"name":"achan_pending","readOnly":true},
                    {"name":"achan_inspect","readOnly":true},
                    {"name":"achan_doctor","readOnly":true},
                    {"name":"achan_item_check","readOnly":true},
                    {"name":"achan_item_plan","readOnly":true}
                ]}
            })
        );
        assert!(snapshot(tmp.path()).is_empty());
    }
}

#[test]
fn channel_status_is_read_only_and_projects_only_counts_and_times() {
    let tmp = fixture();
    let root = tmp.path();
    let help = check(achan(root).args(["status", "--help"]).output().unwrap(), 0);
    assert!(help.contains("--channels --json"));
    let human = achan(root).args(["status", "--channels"]).output().unwrap();
    assert!(String::from_utf8_lossy(&human.stderr).contains("--channels --json"));
    assert!(check(human, 2).is_empty());
    fs::write(
        root.join("workspace.config.yaml"),
        CONFIG.replace("items/pending", "queue").replace(
            "    receipts:",
            "    cursors: history/runs.jsonl\n    receipts:",
        ),
    )
    .unwrap();
    let read = || {
        let before = snapshot(root);
        let text = check(
            achan(root)
                .args(["status", "--channels", "--json"])
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(snapshot(root), before);
        serde_json::from_str::<Value>(&text).unwrap()
    };
    assert_eq!(
        read(),
        serde_json::json!({"ok":true,"channels":[
            {"channel":"cloud","pending":0,"receipts":0,"cursors":0,"last_run_at":null},
            {"channel":"incoming","pending":0,"receipts":0,"cursors":0,"last_run_at":null}
        ]})
    );

    assert!(import_file(root).contains("imported"));
    let log = root.join("inbox/_state/index.jsonl");
    let mut rows = fs::read_to_string(&log).unwrap();
    rows.push_str(
        r#"{"channel":"cloud","id":"SYNTHETIC_SECRET","at":"2026-01-01T10:00:00Z","status":"done"}
{"event":"reroute","note":"SYNTHETIC_BODY"}
{"event":"legacy","channel":"SYNTHETIC_SECRET"}"#,
    );
    fs::write(&log, rows).unwrap();
    fs::create_dir(root.join("inbox/history")).unwrap();
    fs::write(root.join("inbox/history/runs.jsonl"), r#"{"schema":"sync-cursor/v1","channel":"cloud","last_run_at":"2026-01-02T02:00:00+02:00","account":"SYNTHETIC_SECRET"}
{"schema":"sync-cursor/v1","channel":"cloud","last_run_at":"2026-01-02T08:00:00+09:00"}
{"schema":"sync-cursor/v1","channel":"cloud","last_run_at":"SYNTHETIC_BODY"}
{"schema":"sync-cursor/v1","channel":"incoming","seen_ids":["SYNTHETIC_SECRET"]}
{"schema":"sync-cursor/v1","channel":"SYNTHETIC_BODY","last_run_at":"2026-01-03T00:00:00Z"}"#).unwrap();
    assert_eq!(
        read(),
        serde_json::json!({"ok":true,"channels":[
            {"channel":"cloud","pending":0,"receipts":1,"cursors":3,"last_run_at":"2026-01-02T00:00:00Z"},
            {"channel":"incoming","pending":1,"receipts":1,"cursors":1,"last_run_at":null}
        ]})
    );

    fs::remove_file(log).unwrap();
    let error = read();
    assert_eq!(error["ok"], false);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("no intake receipt")
    );
    assert!(error.get("channels").is_none());
}

#[cfg(unix)]
#[test]
fn channel_status_rejects_linked_configuration() {
    let tmp = fixture();
    let other = fixture();
    let config = tmp.path().join("workspace.config.yaml");
    fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink(other.path().join("workspace.config.yaml"), config).unwrap();
    let text = check(
        achan(tmp.path())
            .args(["status", "--channels", "--json"])
            .output()
            .unwrap(),
        0,
    );
    let error: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(error["ok"], false);
    assert!(error.get("channels").is_none());
}

#[test]
fn manifest_help_without_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let help = check(achan(tmp.path()).arg("--help").output().unwrap(), 0);
    // Suite checks the first token on each line when probing the CLI.
    assert!(
        help.lines()
            .any(|line| line.split_whitespace().next() == Some("manifest"))
    );
    for args in [["help", "manifest"], ["manifest", "--help"]] {
        let topic = check(achan(tmp.path()).args(args).output().unwrap(), 0);
        assert!(topic.contains("achan manifest --json"));
    }
    let human = check(achan(tmp.path()).arg("manifest").output().unwrap(), 0);
    assert!(human.contains("achan") && human.contains(env!("CARGO_PKG_VERSION")));
    assert!(snapshot(tmp.path()).is_empty());
}

#[test]
fn race_two_processes_and_replay_by_hash() {
    let tmp = fixture();
    let root = tmp.path();
    let mut children = Vec::new();
    for _ in 0..2 {
        children.push(
            achan(root)
                .args(["drop", "import", SECRET, "--channel", "incoming", "--json"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut results: Vec<_> = children
        .into_iter()
        .map(|p| check(p.wait_with_output().unwrap(), 0))
        .collect();
    results.sort();
    assert_eq!(
        results,
        [
            "{\"outcome\":\"duplicate\"}\n",
            "{\"outcome\":\"imported\"}\n"
        ]
    );
    fs::write(root.join("renamed"), BODY).unwrap();
    let before = snapshot(root);
    let replay = check(
        achan(root)
            .args(["drop", "import", "renamed", "--channel", "incoming"])
            .output()
            .unwrap(),
        0,
    );
    assert!(replay.contains("Already recorded"));
    assert_eq!(snapshot(root), before);
    let bytes = fs::read(root.join("inbox/_state/index.jsonl")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(SECRET));
    assert!(!String::from_utf8_lossy(&bytes).contains(BODY));
    let ledger = Ledger::parse(&bytes, Log::Receipts).unwrap();
    assert_eq!(ledger.rows().len(), 1);
    let row = &ledger.rows()[0];
    for key in [
        "schema",
        "run_id",
        "ts",
        "event",
        "item_id",
        "channel",
        "provider",
        "kind",
        "status",
        "dedupe_key",
        "source",
        "dest",
    ] {
        assert!(row[key].is_string(), "{key}");
    }
    assert_eq!(row["event"], "intake");
    assert_eq!(
        fs::read_dir(root.join("inbox/items/pending"))
            .unwrap()
            .count(),
        1
    );
    assert!(!root.join("inbox/_state/sync-cursors.jsonl").exists());
}

#[test]
fn provider_identity_and_configured_layout() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        CONFIG
            .replace("items/pending", "queue")
            .replace("manifest.yaml", "item.yml")
            .replace("raw_dir: raw", "raw_dir: files")
            .replace("_state/index.jsonl", "history/rows.jsonl"),
    )
    .unwrap();
    let source = "inbox/drop/cloud/drive/자료.txt";
    fs::create_dir_all(root.join("inbox/drop/cloud/drive")).unwrap();
    for (id, content, expected) in [
        (NATIVE_ID, BODY, "imported"),
        ("other", BODY, "imported"),
        (NATIVE_ID, "changed", "duplicate"),
    ] {
        fs::write(root.join(source), content).unwrap();
        let out = check(
            achan(root)
                .args([
                    "drop",
                    "import",
                    source,
                    "--channel",
                    "cloud",
                    "--provider-id",
                    id,
                    "--json",
                ])
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["outcome"],
            expected
        );
    }
    let bytes = fs::read(root.join("inbox/history/rows.jsonl")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(SECRET));
    assert!(!String::from_utf8_lossy(&bytes).contains(BODY));
    let log = Ledger::parse(&bytes, Log::Receipts).unwrap();
    assert_eq!(log.rows().len(), 2);
    for (row, native) in log.rows().iter().zip([NATIVE_ID, "other"]) {
        let expected = format!("sandbox:{native}");
        assert_eq!(row["dedupe_key"], expected);
        let item = root
            .join("inbox/queue")
            .join(row["item_id"].as_str().unwrap());
        let manifest = Manifest::parse(&fs::read(item.join("item.yml")).unwrap()).unwrap();
        assert_eq!(
            manifest.data()["dedupe_key"].as_str(),
            Some(expected.as_str())
        );
        assert_eq!(manifest.data()["source"]["message_id"], native);
        assert_eq!(manifest.data()["kind"], "document");
        assert_eq!(manifest.data()["metadata"]["source_kind"], "drive");
        assert_eq!(
            fs::read_to_string(item.join("files/자료.txt")).unwrap(),
            BODY
        );
    }
}

#[test]
fn diagnostics_are_read_only_with_untrusted_records_and_parse_errors() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    let pending = root.join("inbox/items/pending/legacy-001");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&pending).unwrap();
    let files = [
        (
            state.join("index.jsonl"),
            include_str!("fixtures/receipts.jsonl"),
        ),
        (
            state.join("sync-cursors.jsonl"),
            include_str!("fixtures/cursors.jsonl"),
        ),
        (
            pending.join("manifest.yaml"),
            include_str!("fixtures/manifest.yaml"),
        ),
        (root.join("workspace.config.yaml"), CONFIG),
    ];
    for (file, text) in &files {
        fs::write(file, text).unwrap();
    }
    for bad in 0..=files.len() {
        if bad < files.len() {
            fs::write(&files[bad].0, format!("[{SECRET},{BODY}")).unwrap();
        }
        let ok = bad == files.len();
        let before = snapshot(root);
        for command in ["status", "doctor"] {
            let code = i32::from(!ok && command == "doctor");
            let text = check(achan(root).arg(command).output().unwrap(), code);
            assert!(text.contains(if ok { "Inbox" } else { "Attention" }));
            let json = check(
                achan(root)
                    .args([command, "--json", "--color=always"])
                    .output()
                    .unwrap(),
                code,
            );
            assert!(!json.as_bytes().contains(&27));
            let doc: Value = serde_json::from_str(&json).unwrap();
            assert_eq!(doc["ok"], ok);
            if ok {
                assert_eq!(
                    doc["counts"],
                    serde_json::json!({"pending":1,"receipts":4,"cursors":3})
                );
            }
        }
        assert_eq!(snapshot(root), before);
        if !ok {
            fs::write(&files[bad].0, files[bad].1).unwrap();
        }
    }
}

#[test]
fn standard_streams_color_help_and_usage() {
    let tmp = fixture();
    let root = tmp.path();
    let before = snapshot(root);
    let golden = " achan Status\n\n> Inbox\n  Pending:   0\n  Receipts:  0\n  Cursors:   0\n";
    let plain = check(
        achan(root)
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "1")
            .args(["status", "--color=auto"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(plain, golden);
    {
        let mut cmd = achan(root);
        let out = check(cmd.args(["status", "--color=always"]).output().unwrap(), 0);
        assert!(
            out.contains("[1;34m achan Status")
                && out.contains("[1;35m> Inbox")
                && out.contains("[34mPending:")
        );
    }
    assert!(
        check(
            achan(root)
                .env("FORCE_COLOR", "1")
                .arg("doctor")
                .output()
                .unwrap(),
            0
        )
        .as_bytes()
        .contains(&27)
    );
    for args in [
        vec!["help"],
        vec!["--help"],
        vec!["help", "drop", "import"],
        vec!["doctor", "-h"],
    ] {
        let help = check(achan(root).args(args).output().unwrap(), 0);
        assert!(help.lines().all(|line| line.len() <= 80));
    }
    for (args, code) in [
        (vec!["drop", "import", SECRET, "--channel", SECRET], 1),
        (vec!["status", "--color", SECRET], 2),
        (vec![SECRET], 2),
    ] {
        let out = achan(root).args(args).output().unwrap();
        assert!(out.stderr.starts_with(b"achan: "));
        assert!(check(out, code).is_empty());
    }
    assert_eq!(snapshot(root), before);
}

#[test]
fn legacy_native_key_blocks_reimport_and_bad_tail_blocks_writes() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let row = r#"{"schema":"inbox-receipt/v1","event":"ingest","provider":"sandbox","item_id":"stable","dedupe_key":"older"}"#;
    fs::write(&log, row).unwrap();
    let command = || {
        achan(root)
            .args([
                "drop",
                "import",
                SECRET,
                "--channel",
                "cloud",
                "--provider-id",
                "older",
                "--json",
            ])
            .output()
            .unwrap()
    };
    assert!(check(command(), 0).contains("duplicate"));
    let qualified = row.replace(r#""dedupe_key":"older""#, r#""dedupe_key":"sandbox:older""#);
    fs::write(&log, &qualified).unwrap();
    assert!(check(command(), 0).contains("duplicate"));
    assert_eq!(fs::read_to_string(&log).unwrap(), qualified);
    let corrupt = format!("{row}\n{{{SECRET}");
    fs::write(&log, &corrupt).unwrap();
    assert!(check(command(), 1).is_empty());
    assert_eq!(fs::read_to_string(log).unwrap(), corrupt);
    assert!(!root.join("inbox/items").exists());
}

#[test]
fn refuse_redirected_workspace_and_traversal_before_creating_state() {
    let tmp = fixture();
    let root = tmp.path();
    let outside = tempfile::tempdir().unwrap();
    for config in [
        CONFIG.replace(
            "root: inbox",
            &format!("root: '{}'", outside.path().display()),
        ),
        CONFIG.replace("items/pending", "../escape"),
        CONFIG.replace("manifest.yaml", "../escape"),
        CONFIG.replace("_state/index.jsonl", "_state/sync-cursors.jsonl"),
    ] {
        fs::write(root.join("workspace.config.yaml"), config).unwrap();
        let before = snapshot(root);
        let out = achan(root)
            .args(["drop", "import", SECRET, "--channel", "incoming"])
            .output()
            .unwrap();
        assert!(check(out, 1).is_empty());
        assert_eq!(before, snapshot(root));
        assert!(snapshot(outside.path()).is_empty());
    }
}

fn import_file(root: &Path) -> String {
    check(
        achan(root)
            .args(["drop", "import", SECRET, "--channel", "incoming", "--json"])
            .output()
            .unwrap(),
        0,
    )
}

#[test]
fn digest_first_blocks_each_native_id_across_channels_without_changes() {
    let tmp = fixture();
    let root = tmp.path();
    assert!(import_file(root).contains("imported"));
    let before = snapshot(root);
    for (channel, id) in [("incoming", "A"), ("incoming", "B"), ("cloud", NATIVE_ID)] {
        let out = achan(root)
            .args([
                "drop",
                "import",
                SECRET,
                "--channel",
                channel,
                "--provider-id",
                id,
            ])
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&out.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(check(out, 1).is_empty());
        assert!(message.contains("nothing was imported"));
        assert!(message.contains("without a provider ID has the same bytes"));
        assert!(message.contains("Check whether this is the same event"));
        assert!(message.contains("keep the source file"));
        assert!(message.contains("This version cannot import it"));
        assert!(!message.contains("pending item"));
        assert!(snapshot(root) == before, "workspace changed on refusal");
    }
}

#[test]
fn settled_items_survive_missing_receipts_and_renamed_directories() {
    for state in ["done", "failed", "duplicate", "rejected"] {
        let tmp = fixture();
        let root = tmp.path();
        let terminal = if state == "done" {
            root.join("inbox/items/done")
        } else {
            fs::write(
                root.join("workspace.config.yaml"),
                CONFIG.replace(
                    "  paths:",
                    &format!("  paths:\n    {state}: archive/{state}"),
                ),
            )
            .unwrap();
            root.join("inbox/archive").join(state)
        };
        assert!(import_file(root).contains("imported"));
        let pending = root.join("inbox/items/pending");
        let item = fs::read_dir(&pending).unwrap().next().unwrap().unwrap();
        fs::create_dir_all(&terminal).unwrap();
        let moved = terminal.join(item.file_name());
        fs::rename(item.path(), &moved).unwrap();
        fs::remove_file(root.join("inbox/_state/index.jsonl")).unwrap();
        if state != "done" {
            // Force a match on key alone, independent of generated IDs.
            let manifest = moved.join("manifest.yaml");
            let data = fs::read_to_string(&manifest)
                .unwrap()
                .replace(item.file_name().to_str().unwrap(), "old-item");
            fs::write(manifest, data).unwrap();
            fs::rename(moved, terminal.join("old-item-copy-2")).unwrap();
        }
        let before = snapshot(root);
        assert!(import_file(root).contains("duplicate"), "{state}");
        assert_eq!(before, snapshot(root));
        assert!(snapshot(&pending).is_empty());
    }
}

// A fresh drop, because a known one is settled before terminal items are read.
fn refused_import(root: &Path) -> Value {
    fs::write(root.join("fresh.txt"), "synthetic fresh drop").unwrap();
    let before = snapshot(root);
    let args = ["drop", "import", "fresh.txt", "--channel", "incoming"];
    let out = achan(root).args(args).arg("--json").output().unwrap();
    let text = String::from_utf8_lossy(&out.stderr).replace(char::is_whitespace, "");
    let result: Value = serde_json::from_str(&check(out, 1)).unwrap();
    let path = result["terminal"]["path"].as_str().unwrap();
    assert!(text.contains(path), "{text}");
    assert!(
        before == snapshot(root),
        "refused import changed the workspace"
    );
    result
}

fn failed_doctor(root: &Path) -> Value {
    let before = snapshot(root);
    let run = |args: &[&str]| check(achan(root).arg("doctor").args(args).output().unwrap(), 1);
    let mut result: Value = serde_json::from_str(&run(&["--json"])).unwrap();
    // Only doctor reports filing, also when another check fails.
    let filing = result.as_object_mut().unwrap().remove("filing").unwrap();
    assert_eq!(filing["switch"], "off");
    let path = result["terminal"]["path"].as_str().unwrap();
    assert!(run(&[]).replace(char::is_whitespace, "").contains(path));
    let receipts = run(&["--receipts", "--json"]);
    assert!(receipts.contains("run achan doctor") && !receipts.contains(path));
    assert!(before == snapshot(root), "doctor changed the workspace");
    result
}

#[test]
fn unreadable_terminal_manifest_is_named_by_doctor_and_import() {
    for state in ["done", "failed", "duplicate", "rejected"] {
        let tmp = fixture();
        let root = tmp.path();
        let item = root.join(format!("inbox/items/{state}/synthetic-item"));
        fs::create_dir_all(&item).unwrap();
        // Manifests of older tools: none, empty and partial.
        for old in [None, Some(""), Some("status: done\n")] {
            if let Some(text) = old {
                fs::write(item.join("manifest.yaml"), text).unwrap();
            }
            check(achan(root).arg("doctor").output().unwrap(), 0);
            assert!(!root.join("inbox/_state").exists(), "doctor took the lock");
            let other = fixture();
            let item = other
                .path()
                .join(format!("inbox/items/{state}/synthetic-item"));
            fs::create_dir_all(&item).unwrap();
            if let Some(text) = old {
                fs::write(item.join("manifest.yaml"), text).unwrap();
            }
            assert!(import_file(other.path()).contains("imported"));
        }
        fs::write(
            item.join("manifest.yaml"),
            format!("note: {BODY}: broken\n"),
        )
        .unwrap();
        let found = failed_doctor(root);
        assert!(!root.join("inbox/_state").exists(), "doctor took the lock");
        let path = format!("items/{state}/synthetic-item");
        assert_eq!(found["terminal"]["path"], path);
        assert_eq!(found["terminal"]["error"], found["error"]);
        assert!(found["error"].as_str().unwrap().contains("YAML document"));
        // A first import without state or ledger creates neither.
        assert_eq!(refused_import(root), found);

        fs::write(item.join("manifest.yaml"), "status: done\n").unwrap();
        assert!(import_file(root).contains("imported"));
        fs::write(
            item.join("manifest.yaml"),
            format!("note: {BODY}: broken\n"),
        )
        .unwrap();
        assert_eq!(refused_import(root), found);
        // A recorded item is a duplicate before terminal items are read.
        assert!(import_file(root).contains("duplicate"));
        fs::remove_file(root.join("inbox/_state/achan.lock")).unwrap();
        assert!(import_file(root).contains("duplicate"));
    }
}

#[test]
fn file_of_a_pending_provider_item_is_a_duplicate_before_terminal_items() {
    let tmp = fixture();
    let root = tmp.path();
    let args = ["drop", "import", SECRET, "--channel", "incoming"];
    let named = achan(root)
        .args(args)
        .args(["--provider-id", "A", "--json"])
        .output();
    assert!(check(named.unwrap(), 0).contains("imported"));
    break_terminal(root, "synthetic-item");
    let before = snapshot(root);
    assert!(import_file(root).contains("duplicate"));
    assert!(before == snapshot(root), "duplicate changed the workspace");
}

fn break_terminal(root: &Path, name: &str) -> PathBuf {
    let file = root.join(format!("inbox/items/done/{name}/manifest.yaml"));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "note: synthetic: broken\n").unwrap();
    file
}

#[test]
fn pending_hold_does_not_hide_the_terminal_item_that_blocks_its_repair() {
    let tmp = fixture();
    let root = tmp.path();
    import_file(root);
    fs::remove_file(root.join("inbox/_state/index.jsonl")).unwrap();
    let file = break_terminal(root, "synthetic-item");
    let found = failed_doctor(root);
    assert_eq!(found["pending"]["reasons"]["missing_receipt"], 1);
    assert_eq!(found["terminal"]["path"], "items/done/synthetic-item");
    // Each cause keeps its own step, in JSON and in text.
    let step = found["terminal"]["error"].as_str().unwrap();
    assert!(step.contains("YAML document"), "{found}");
    assert!(!found["error"].as_str().unwrap().contains("YAML"));
    let text = check(achan(root).arg("doctor").output().unwrap(), 1);
    assert!(text.contains("YAML document"), "{text}");
    // The summary counts every failure line.
    assert!(text.contains("2 failed"), "{text}");
    let failures = text.lines().filter(|line| line.starts_with("  x  "));
    assert_eq!(failures.count(), 2, "{text}");
    // Both steps are needed: the replay is refused until the item is readable.
    fs::remove_file(file).unwrap();
    assert!(import_file(root).contains("recovered"));
    check(achan(root).arg("doctor").output().unwrap(), 0);
}

#[test]
fn unreadable_receipt_log_does_not_hide_the_terminal_item() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("inbox/_state/index.jsonl")).unwrap();
    let report = |code| {
        let before = snapshot(root);
        let out = achan(root)
            .args(["doctor", "--receipts", "--json"])
            .output();
        let text = check(out.unwrap(), code);
        assert!(before == snapshot(root), "doctor changed the workspace");
        assert!(!text.contains("synthetic"), "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let alone = report(1);
    assert!(alone["error"].is_string() && alone.get("terminal").is_none());
    break_terminal(root, "synthetic-item");
    let both = report(1);
    assert_eq!(both["error"], alone["error"]);
    // No counts stand in for a log that was not read.
    assert!(both.get("receipts").is_none(), "{both}");
    let terminal = both["terminal"]["error"].as_str().unwrap();
    assert!(terminal.contains("run achan doctor"), "{both}");
    assert_ne!(both["terminal"]["error"], both["error"]);
    assert!(both["terminal"].get("path").is_none(), "{both}");
}

#[cfg(unix)]
#[test]
fn pending_hold_does_not_hide_a_terminal_file_error() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture();
    let root = tmp.path();
    import_file(root);
    fs::remove_file(root.join("inbox/_state/index.jsonl")).unwrap();
    let file = break_terminal(root, "synthetic-item");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&file).is_ok() {
        return; // The superuser can read it.
    }
    for args in [&["--json"][..], &["--receipts", "--json"]] {
        let out = check(achan(root).arg("doctor").args(args).output().unwrap(), 1);
        let found: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(found["pending"]["reasons"]["missing_receipt"], 1);
        assert!(found["terminal"]["error"].is_string(), "{found}");
        assert_ne!(found["terminal"]["error"], found["error"]);
        assert!(found["terminal"].get("path").is_none(), "{found}");
    }
}

#[test]
fn first_unreadable_terminal_item_is_named_in_name_order() {
    let tmp = fixture();
    let root = tmp.path();
    for name in ["f", "b", "h", "a", "g", "c", "e", "d"] {
        break_terminal(root, name);
    }
    for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        let found = failed_doctor(root);
        assert_eq!(found["terminal"]["path"], format!("items/done/{name}"));
        fs::remove_dir_all(root.join("inbox/items/done").join(name)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn terminal_manifest_that_is_a_pipe_is_refused_without_waiting() {
    let tmp = fixture();
    let root = tmp.path();
    let file = break_terminal(root, "synthetic-item");
    fs::remove_file(&file).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&file)
            .status()
            .unwrap()
            .success()
    );
    let args = ["doctor", "--json"];
    let found = check(achan(root).args(args).output().unwrap(), 1);
    assert!(found.contains("regular file"), "{found}");
    assert!(found.contains("items/done/synthetic-item"), "{found}");
}

// Other file systems may refuse such a name.
#[cfg(target_os = "linux")]
#[test]
fn terminal_item_name_that_is_not_utf8_is_escaped() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = fixture();
    let root = tmp.path();
    // The second name is what the first one is escaped to.
    for (name, shown) in [
        (&b"item-\xff"[..], r"items/done/item-\xff"),
        (br"item-\xff", r"items/done/item-\\xff"),
    ] {
        let item = root
            .join("inbox/items/done")
            .join(std::ffi::OsStr::from_bytes(name));
        fs::create_dir_all(&item).unwrap();
        fs::write(item.join("manifest.yaml"), "note: synthetic: broken\n").unwrap();
        let args = ["doctor", "--json"];
        let found = check(achan(root).args(args).output().unwrap(), 1);
        let found: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["terminal"]["path"], shown);
        fs::remove_dir_all(item).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn linked_terminal_item_is_named_by_doctor_and_import() {
    use std::os::unix::fs::symlink;
    for whole in [true, false] {
        let tmp = fixture();
        let root = tmp.path();
        assert!(import_file(root).contains("imported"));
        let done = root.join("inbox/items/done");
        let other = root.join("elsewhere");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("manifest.yaml"), BODY).unwrap();
        if whole {
            fs::create_dir_all(&done).unwrap();
            symlink(&other, done.join("linked")).unwrap();
        } else {
            fs::create_dir_all(done.join("linked")).unwrap();
            let link = done.join("linked/manifest.yaml");
            symlink(other.join("manifest.yaml"), link).unwrap();
        }
        let found = failed_doctor(root);
        assert_eq!(found["terminal"]["path"], "items/done/linked");
        assert!(found["error"].as_str().unwrap().contains("symbolic link"));
        assert_eq!(refused_import(root), found);
    }
}

#[test]
fn keyless_legacy_intake_is_not_repaired_twice() {
    let tmp = fixture();
    let root = tmp.path();
    import_file(root);
    let log = root.join("inbox/_state/index.jsonl");
    let mut row: Value = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    row.as_object_mut().unwrap().remove("dedupe_key");
    // The recorded pending item settles it before terminal items are read.
    let broken = break_terminal(root, "synthetic-item");
    for event in ["ingest", "intake"] {
        row["event"] = event.into();
        fs::write(&log, row.to_string()).unwrap();
        let before = snapshot(root);
        assert!(import_file(root).contains("duplicate"));
        assert_eq!(before, snapshot(root));
    }
    fs::remove_file(broken).unwrap();
    fs::remove_file(&log).unwrap();
    let before = snapshot(root);
    let report = check(achan(root).args(["doctor", "--json"]).output().unwrap(), 1);
    assert!(report.contains("no intake receipt"));
    assert_eq!(before, snapshot(root));
    assert!(import_file(root).contains("recovered"));
}

#[test]
fn unrelated_orphan_is_reported_but_does_not_block_writing() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join("inbox/items/pending/orphan")).unwrap();
    assert!(import_file(root).contains("imported"));
    let report = check(achan(root).arg("doctor").output().unwrap(), 1);
    assert!(report.contains("no manifest"));
}

#[cfg(unix)]
#[test]
fn replacement_preserves_existing_log_mode() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture();
    let root = tmp.path();
    let log = root.join("inbox/_state/index.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "").unwrap();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o640)).unwrap();
    import_file(root);
    assert_eq!(
        fs::metadata(log).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
fn legacy_qualified_manifest_alone_blocks_reimport_without_disclosing_id() {
    let tmp = fixture();
    let root = tmp.path();
    let item = root.join("inbox/items/done/legacy-001");
    fs::create_dir_all(&item).unwrap();
    let manifest = include_str!("fixtures/manifest.yaml")
        .replace("provider: local", "provider: sandbox")
        .replace("channel: incoming", "channel: cloud")
        .replace("status: pending", "status: done")
        .replace("legacy-key", "sandbox:synthetic-id:0042");
    fs::write(item.join("manifest.yaml"), &manifest).unwrap();
    for json in [false, true] {
        let run = |name: &str| {
            let mut cmd = achan(root);
            if json {
                cmd.arg("--json");
            }
            cmd.args([
                "drop",
                "import",
                name,
                "--channel",
                "cloud",
                "--provider-id",
                NATIVE_ID,
            ])
            .output()
            .unwrap()
        };
        let text = check(run(SECRET), 0);
        assert!(text.contains(if json {
            "duplicate"
        } else {
            "Already recorded"
        }));
        assert!(check(run("missing"), 1).is_empty());
    }
    assert_eq!(
        fs::read_to_string(item.join("manifest.yaml")).unwrap(),
        manifest
    );
    assert!(!root.join("inbox/items/pending").exists());
    assert!(!root.join("inbox/_state/index.jsonl").exists());
}

#[test]
fn standalone_drop_already_carried_by_a_bundle_is_not_restaged() {
    for state in ["pending", "done"] {
        let tmp = fixture();
        let root = tmp.path();
        let item = root.join("inbox/items").join(state).join("legacy-001");
        fs::create_dir_all(item.join("raw")).unwrap();
        fs::create_dir_all(root.join("inbox/_state")).unwrap();
        fs::write(root.join("inbox/_state/achan.lock"), []).unwrap();
        let manifest = include_str!("fixtures/manifest.yaml")
            .replace("status: pending", &format!("status: {state}"))
            .replace("kind: file", "kind: bundle")
            .replace("legacy-key", "local:bundle-01")
            .replace(
                "files: []",
                "files:
  - path: raw/message.txt
    role: primary
    sha256: e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
  - path: raw/attachment.txt
    role: attachment
    sha256: 73be31e6b025a82989f67ae920444e8f50bfa510021fbfce80fd29a739f3dc00",
            );
        fs::write(item.join("manifest.yaml"), manifest).unwrap();
        fs::write(item.join("raw/message.txt"), []).unwrap();
        fs::write(item.join("raw/attachment.txt"), "carried attachment").unwrap();
        fs::write(root.join(SECRET), "carried attachment").unwrap();
        let before = snapshot(root);
        assert!(import_file(root).contains("duplicate"), "{state}");
        assert_eq!(snapshot(root), before);
        // An explicit native ID still takes precedence over the content hash.
        let output = achan(root)
            .args([
                "drop",
                "import",
                SECRET,
                "--channel",
                "incoming",
                "--provider-id",
                NATIVE_ID,
                "--json",
            ])
            .output()
            .unwrap();
        assert!(check(output, 0).contains("imported"));
    }
}

#[test]
fn legacy_receipt_diagnostics() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let cursors = state.join("sync-cursors.jsonl");
    let mixed = [
        r#"{"event":"legacy/custom","note":"SYNTHETIC_BODY"}"#,
        r#"{"at":"2026-01-01T10:00:00Z","channel":"cloud","id":"synthetic-id:0042","status":"done","dedupe_key":"SYNTHETIC_SECRET","dest":"review"}"#,
        r#"{"channel":"cloud","item_id":"SYNTHETIC_SECRET","at":"2026-01-01T10:00:00Z","status":"failed"}"#,
        r#"{"action":"route","channel":"cloud","ts":"2026-01-02T10:00:00Z","src":"in","dst":"review","files":["SYNTHETIC_SECRET"]}"#,
        r#"{"schema":"inbox-receipt/v1","action":"route","channel":"cloud","ts":"2026-01-03T10:00:00Z","items":["SYNTHETIC_BODY"],"count":1,"dest":"review"}"#,
        r#"{"schema":"inbox-receipt/v1","id":"SYNTHETIC_SECRET","channel":"cloud","status":"done","processed_at":"2026-01-04T10:00:00Z","destinations":["review"]}"#,
        r#"{"schema":"inbox-receipt/v1","event":"intake","item_id":"synthetic-id:0042"}"#,
    ];
    let original = mixed.join("\r\n");
    fs::write(&log, &original).unwrap();
    fs::write(&cursors, include_bytes!("fixtures/cursors.jsonl")).unwrap();
    let before = snapshot(root);
    for command in ["status", "doctor"] {
        let readable = check(achan(root).arg(command).output().unwrap(), 0);
        assert!(readable.contains("Inbox"));
        assert_eq!(before, snapshot(root));
        let json = check(achan(root).args([command, "--json"]).output().unwrap(), 0);
        let result: Value = serde_json::from_str(&json).unwrap();
        let mut expected = serde_json::json!({"ok":true,"counts":{"pending":0,"receipts":mixed.len(),"cursors":3}});
        if command == "doctor" {
            expected["filing"] = serde_json::json!({"switch":"off","unfinished":0,
                "foreign_routes":{"total":2,"after_first_achan":0}});
        }
        assert_eq!(result, expected);
        assert_eq!(before, snapshot(root));
    }
    for (path, bad) in [
        (&log, format!("{original}\n{{SYNTHETIC_SECRET")),
        (&log, mixed[1].replace("\"at\":", "\"event\":null,\"at\":")),
        // Both values are valid on their own. The last one must not hide the first.
        (&log, r#"{"event":"route","event":"intake"}"#.into()),
        (
            &log,
            r#"{"event":"intake","item_id":"SYNTHETIC_SECRET","item_id":"synthetic-id:0042"}"#
                .into(),
        ),
        (&log, mixed[4].replace("/v1", "/v9")),
        (&log, mixed[3].replace("\"dst\"", "\"unknown\"")),
        (&cursors, mixed[1].into()),
    ] {
        let old = fs::read(path).unwrap();
        fs::write(path, bad).unwrap();
        let unchanged = snapshot(root);
        for command in ["status", "doctor"] {
            let json = check(
                achan(root).args([command, "--json"]).output().unwrap(),
                i32::from(command == "doctor"),
            );
            assert_eq!(serde_json::from_str::<Value>(&json).unwrap()["ok"], false);
            assert_eq!(unchanged, snapshot(root));
        }
        fs::write(path, old).unwrap();
    }
}

#[test]
fn historical_receipt_diagnostics_count_each_row_without_disclosure() {
    use serde_json::json;
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        CONFIG.replace("_state/index.jsonl", "history/rows.jsonl"),
    )
    .unwrap();
    let log = root.join("inbox/history/rows.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    let rows = [
        r#"{"channel":"cloud","status":"done","item_id":"ex-a","action":"move","ts":"2026-01-07T10:00:00Z","dedupe_key":"example-a","files":2}"#,
        r#"{"event":"legacy/custom","note":"SYNTHETIC_BODY"}"#,
        r#"{"channel":"cloud","status":"done","id":"ex-b","dedupe_key":"SYNTHETIC_SECRET","received_at":"2026-01-07T10:00:00Z"}"#,
        r#"{"channel":"cloud","status":"done","item_id":"ex-c","done_at":"2026-01-07T10:00:00Z","routed_to":"review"}"#,
        r#"{"channel":"cloud","action":"route","id":"ex-d","status":"done","processed_at":"2026-01-07","destination":"review"}"#,
        r#"{"channel":"cloud","action":"route","src":"incoming","dst":"review","files":2,"ts":"2026-01-07T10:00:00Z"}"#,
    ];
    let missing =
        r#"{"status":"done","id":"ex-e","action":"move","completed_at":"2026-01-07T10:00:00Z"}"#;
    let mismatch = r#"{"schema":"inbox-receipt/v1","channel":"cloud","action":"route","ts":"2026-01-07T10:00:00Z","items":["ex-f"],"count":2}"#;
    let diagnose = |exit| {
        let output = achan(root)
            .args(["doctor", "--receipts", "--json"])
            .output()
            .unwrap();
        assert!(output.stderr.is_empty());
        serde_json::from_str::<Value>(&check(output, exit)).unwrap()
    };
    let help = check(achan(root).args(["doctor", "--help"]).output().unwrap(), 0);
    assert!(help.contains("--receipts"));
    check(
        achan(root).args(["doctor", "--receipts"]).output().unwrap(),
        2,
    );
    let before = snapshot(root);
    assert_eq!(diagnose(0)["receipts"]["total"], 0);
    assert_eq!(before, snapshot(root));
    for (input, historical, events, held, reasons) in [
        (rows.join("\r\n"), 5, 1, 0, json!({})),
        (missing.to_owned(), 0, 0, 1, json!({"missing_scope":1})),
        (mismatch.to_owned(), 0, 0, 1, json!({"count_mismatch":1})),
        (
            [missing, &rows.join("\r\n"), "", mismatch].join("\r\n"),
            5,
            1,
            2,
            json!({"missing_scope":1,"count_mismatch":1}),
        ),
        (
            [
                "{SYNTHETIC_SECRET",
                r#"{"event":"x","event":"y"}"#,
                r#"{"event":null,"status":"done","id":"synthetic-id:0042"}"#,
                rows[0],
                rows[1],
            ]
            .join("\n"),
            1,
            1,
            3,
            json!({"malformed":2,"invalid_event":1}),
        ),
        (
            [
                r#"{"channel":"cloud","status":"done","id":"a","item_id":"b","processed_at":"2026-02-30"}"#,
                r#"{"channel":"cloud","id":"a","status":"done","done_at":"2026-01-01T00:00:00+32:00"}"#,
                r#"{"channel":"cloud","action":"route","src":"a","dst":"b","processed_at":"2026-02-03","files":-1}"#,
                r#"{"channel":"cloud","id":"a","processed_at":"2026-02-03"}"#,
                r#"{"schema":"SYNTHETIC_SECRET","event":"custom"}"#,
                r#"{"channel":"cloud","id":" ","status":"done","processed_at":"2026-02-03"}"#,
            ].join("\n"),
            0, 0, 6,
            json!({"conflicting_ids":1,"invalid_time":1,"invalid_count":1,"incomplete":1,"unknown_schema":1,"invalid_field":1}),
        ),
    ] {
        fs::write(&log, input).unwrap();
        let before = snapshot(root);
        let ok = held == 0;
        let counts = json!({
            "total":historical+events+held, "accepted":historical+events,
            "historical":historical, "events":events, "held":held, "reasons":reasons
        });
        let mut expected = json!({"ok":ok,"receipts":counts});
        if !ok {
            expected["error"] = "invalid receipt log, check each JSONL row".into();
        }
        assert_eq!(diagnose(i32::from(!ok)), expected);
        for cmd in ["status", "doctor"] {
            let text = check(
                achan(root).args([cmd, "--json"]).output().unwrap(),
                i32::from(!ok && cmd == "doctor"),
            );
            let result: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(result["ok"], ok);
            if ok {
                assert_eq!(result["counts"]["receipts"], historical + events);
            }
        }
        assert_eq!(before, snapshot(root));
    }
    fs::write(&log, rows[0]).unwrap();
    fs::create_dir_all(root.join("inbox/_state")).unwrap();
    fs::write(root.join("inbox/_state/sync-cursors.jsonl"), rows[2]).unwrap();
    let before = snapshot(root);
    let result = diagnose(1);
    assert_eq!(result["ok"], false);
    assert!(result["error"].as_str().unwrap().contains("cursor"));
    assert_eq!(before, snapshot(root));

    // Normal doctor names the offending channel. This projection must not.
    let config = CONFIG.replace("  root: inbox", "  root: inbox\n  owner_requests:\n    identity: test-owner\n    allowed_signers: trust/allowed_signers")
        .replace("    cloud:", "    SYNTHETIC_SECRET:")
        .replace("drop/cloud", "../SYNTHETIC_BODY");
    fs::write(root.join("workspace.config.yaml"), &config).unwrap();
    let before = snapshot(root);
    assert_eq!(
        diagnose(1),
        json!({"ok":false, "error":"invalid workspace configuration, check inbox settings"})
    );
    assert_eq!(before, snapshot(root));

    #[cfg(unix)]
    {
        // A regular file blocks traversal even when running as root.
        fs::write(root.join("inbox/blocked"), BODY).unwrap();
        fs::write(
            root.join("workspace.config.yaml"),
            config.replace("../SYNTHETIC_BODY", "blocked/SYNTHETIC_BODY"),
        )
        .unwrap();
        let before = snapshot(root);
        assert!(matches!(
            achan_core::Workspace::load(root),
            Err(achan_core::Error::DropPathIo { .. })
        ));
        assert_eq!(
            diagnose(1),
            json!({"ok":false, "error":"file operation failed, check file access and free space"})
        );
        assert_eq!(before, snapshot(root));
    }

    fs::remove_file(root.join("workspace.config.yaml")).unwrap();
    let before = snapshot(root);
    assert_eq!(
        diagnose(1),
        json!({"ok":false, "error":"workspace.config.yaml not found, run from the workspace root or pass --workspace"})
    );
    assert_eq!(before, snapshot(root));
}

#[test]
fn historical_receipt_holds_block_append_and_recovery_without_mutation() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let import = || {
        achan(root)
            .args([
                "drop",
                "import",
                SECRET,
                "--channel",
                "cloud",
                "--provider-id",
                NATIVE_ID,
                "--json",
            ])
            .output()
            .unwrap()
    };
    for recovering in [false, true] {
        if recovering {
            fs::remove_file(&log).unwrap();
            check(import(), 0);
        }
        for row in [
            r#"{"status":"done","id":"ex-e","action":"move","completed_at":"2026-01-07T10:00:00Z"}"#,
            r#"{"schema":"inbox-receipt/v1","channel":"cloud","action":"route","ts":"2026-01-07T10:00:00Z","items":["ex-f"],"count":2}"#,
            r#"{"channel":"cloud","action":"route","src":"a","dst":"b","files":2,"ts":"2026-01-07T10:00:00Z"}"#,
            r#"{"channel":"cloud","status":"done","id":"synthetic-id:0042","processed_at":"2026-01-07"}"#,
        ] {
            fs::write(&log, row).unwrap();
            let before = snapshot(root);
            assert!(check(import(), 1).is_empty());
            assert_eq!(before, snapshot(root));
        }
    }
}

#[test]
fn legacy_receipt_conflict_keeps_a_lockless_workspace_untouched() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("index.jsonl"),
        r#"{"channel":"cloud","at":"2026-01-01T10:00:00Z","id":"SYNTHETIC_SECRET","status":"done","dedupe_key":"sandbox:synthetic-id:0042","dest":"review/SYNTHETIC_BODY"}"#,
    ).unwrap();
    let before = snapshot(root);
    for json in [false, true] {
        let mut command = achan(root);
        command.args([
            "drop",
            "import",
            SECRET,
            "--channel",
            "cloud",
            "--provider-id",
            NATIVE_ID,
        ]);
        if json {
            command.arg("--json");
        }
        let out = command.output().unwrap();
        let message = String::from_utf8_lossy(&out.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(check(out, 1).is_empty());
        assert!(message.contains("Check receipt history"));
        assert!(message.contains("pending item, compare its manifest and files"));
        assert_eq!(before, snapshot(root));
    }
}
