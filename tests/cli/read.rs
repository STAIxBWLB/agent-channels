//! Synthetic copies only. The expected envelopes never come from the CLI.
use super::*;
use achan_core::io::{Effect, Provider};
use serde_json::json;
use std::{collections::BTreeSet, process::Stdio};

const NOW: &str = "2026-01-10T12:00:00+09:00";
const STATE: &str = "inbox/_state/reads";
const CONFIG_FILE: &str = "workspace.config.yaml";
const GRANTS: &str = "grants.json";
const COLLECT: &[&str] = &["collect", "all"];

pub(super) fn load(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

pub(super) fn save(path: impl AsRef<Path>, doc: &Value) {
    fs::write(path, serde_json::to_vec(doc).unwrap()).unwrap();
}

pub(super) fn recordings() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/io/read")
}

pub(super) fn cases() -> Vec<Value> {
    let root = recordings();
    let mut cases = load(root.join("records/cases.json"))
        .as_array()
        .unwrap()
        .clone();
    for name in ["telegram", "teams_chat", "teams_channel"] {
        let case = load(root.join(format!("chat/{name}.json")));
        if name == "telegram" {
            for operation in ["message.scan", "export.import"] {
                let mut variant = case.clone();
                variant["source"]["operation"] = json!(operation);
                cases.push(variant);
            }
        }
        cases.push(case);
    }
    cases
}

pub(super) fn case(operation: &str) -> Value {
    cases()
        .into_iter()
        .find(|c| c["source"]["operation"] == operation)
        .unwrap()
}

pub(super) fn page(root: &Path, source: &Value, token: &str) -> PathBuf {
    root.join("pages")
        .join(source["key"].as_str().unwrap())
        .join(format!("{token}.json"))
}

pub(super) fn isolated(cases: &[Value]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(".achan-read"), "achan-read/v1\n").unwrap();
    let mut plan = json!({"schema":"achan-read/v1","now":NOW,"window_days":7,"sources":[]});
    let mut grants = json!({"schema":"achan-grants/v1","grants":[]});
    let mut config = json!({"inbox":{"root":"inbox","channels":{}},"io":{"providers":{}},"channels":{"managed":{}}});
    for case in cases {
        let s = &case["source"];
        let provider = s["provider"].as_str().unwrap();
        let operation = s["operation"].as_str().unwrap();
        let channel = s["channel"].as_str().unwrap();
        let group = if operation.starts_with("teams.") {
            "teams"
        } else {
            provider
        };
        config["inbox"]["channels"][channel] = json!({"provider":provider, "kind":"message"});
        let p = &mut config["io"]["providers"][provider];
        if p.is_null() {
            *p = json!({"enabled":true,"skill":format!("io-{provider}"),"capabilities":[]});
        }
        p["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!(operation));
        let managed = &mut config["channels"]["managed"][group];
        if managed.is_null() {
            *managed = json!({"surfaces":[]});
        }
        managed["surfaces"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":s["resource"],"enabled":true}));
        plan["sources"].as_array_mut().unwrap().push(s.clone());
        let op = Provider::parse(provider)
            .unwrap()
            .resolve(operation)
            .unwrap();
        let mut scopes = op.required_scopes.to_vec();
        scopes.extend(op.any_of_scopes.first().copied());
        if operation == "teams.channel.read" {
            scopes.push("ChannelMessage.Read.All");
        }
        if operation == "mail.read" {
            scopes.push("Mail.Read");
        }
        grants["grants"].as_array_mut().unwrap().push(json!({
            "provider":provider,"operation":operation,"account":s["account"],
            "resource":s["resource"],"team":s["team"],"verified":true,"scopes":scopes
        }));
        let mut input = json!({"schema":"achan-read-page/v1","provider":provider,"account":s["account"],
            "resource":s["resource"],"operation":operation,"token":"0","next":null,"complete":true,"rows":case["rows"]});
        if provider == "telegram" {
            input["helper"] = json!("telegram-helper/v1");
            input["history"] = json!(true);
            input["media"] = json!(true);
        }
        let path = page(root, s, "0");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        save(path, &input);
    }
    save(root.join(CONFIG_FILE), &config);
    save(root.join(GRANTS), &grants);
    save(root.join("read.json"), &plan);
    dir
}

pub(super) fn command(root: &Path, args: &[&str]) -> Command {
    let mut cmd = achan(root);
    cmd.env_clear()
        .env("LC_ALL", "C")
        .env("HOME", root)
        .env("TELEGRAM_SESSION", "PRIVATE_SESSION")
        .env("GOOGLE_APPLICATION_CREDENTIALS", "PRIVATE_CREDENTIALS")
        .env("PATH", root)
        .args(args)
        .arg("--json");
    cmd
}

pub(super) fn report(out: Output, code: i32) -> Value {
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        for marker in [
            "PRIVATE_",
            "fixture.invalid",
            "sample.txt",
            "fixture bytes",
            "Fixture Room",
            "Fixture Member",
            "-4242",
            "channel:sample",
            "chat:sample",
        ] {
            assert!(!text.contains(marker), "sensitive read output");
        }
    }
    let response: Value = serde_json::from_str(&check(out, code)).unwrap();
    assert_eq!(response["ok"], code == 0);
    assert!(response["pairs"].is_array());
    response
}

pub(super) fn run(root: &Path, args: &[&str], code: i32) -> Value {
    report(command(root, args).output().unwrap(), code)
}

pub(super) fn manual(source: &Value) -> [&str; 6] {
    [
        "io",
        "read",
        source["provider"].as_str().unwrap(),
        source["operation"].as_str().unwrap(),
        "--source",
        source["key"].as_str().unwrap(),
    ]
}

fn checkpoint(root: &Path, result: &Value) -> PathBuf {
    let scope = result["source"].as_str().unwrap();
    assert!(scope.len() == 64 && scope.bytes().all(|b| b.is_ascii_hexdigit()));
    root.join(STATE).join(format!("{scope}.json"))
}

fn check_envelopes(root: &Path, result: &Value, case: &Value) {
    let mut expected = case["envelopes"].as_array().unwrap().clone();
    assert_eq!(result["count"], expected.len());
    for handle in result["handles"].as_array().unwrap() {
        let handle = handle.as_str().unwrap();
        assert!(handle.len() == 64 && handle.bytes().all(|b| b.is_ascii_hexdigit()));
        let dir = root.join(STATE).join("artifacts").join(handle);
        let mut envelope = load(dir.join("message.json"));
        let file = dir.join("attachment.bin");
        if file.exists() {
            envelope["bytes"] = json!(fs::read(file).unwrap());
        }
        let index = expected
            .iter()
            .position(|e| e == &envelope)
            .expect("unexpected envelope");
        expected.swap_remove(index);
    }
    assert!(expected.is_empty());
}

fn denied(root: &Path, args: &[&str], reason: &str, launches: usize) {
    let result = run(root, args, 1);
    assert_eq!(result["error"], reason);
    assert_eq!(result["launches"], launches);
}

#[test]
fn whole_command_refusals_report_empty_pairs_without_payloads() {
    let dir = tempfile::tempdir().unwrap();
    for args in [COLLECT, &["stage", "PRIVATE_HANDLE"]] {
        let response = run(dir.path(), args, 1);
        assert_eq!(
            response,
            json!({"ok":false, "error":"unsafe", "launches":0, "sources":[], "pairs":[]})
        );
    }
}

#[test]
fn every_read_matches_its_recording_and_needs_a_grant_even_on_replay() {
    let mut covered = BTreeSet::new();
    for case in cases() {
        let s = &case["source"];
        let args = manual(s);
        covered.insert((args[2].to_owned(), args[3].to_owned()));
        let dir = isolated(std::slice::from_ref(&case));
        let root = dir.path();
        let response = run(root, &args, 0);
        assert_eq!(response["launches"], 1);
        let result = &response["sources"][0];
        check_envelopes(root, result, &case);
        assert!(!checkpoint(root, result).exists());
        save(
            root.join(GRANTS),
            &json!({"schema":"achan-grants/v1","grants":[]}),
        );
        let before = snapshot(root);
        denied(root, &args, "missing_grant", 0);
        assert_eq!(snapshot(root), before);
    }
    for provider in [Provider::Gws, Provider::Mso, Provider::Telegram] {
        for op in provider.operations() {
            if matches!(op.effect, Effect::Read | Effect::Import) {
                assert!(
                    covered.contains(&(provider.as_str().to_owned(), op.name.to_owned())),
                    "missing {provider:?} {}",
                    op.name
                );
            }
        }
    }
}

#[test]
fn scoped_grants_and_settings_refuse_before_launch() {
    let case = case("teams.channel.read");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let grant_file = root.join(GRANTS);
    let original = load(&grant_file);
    for (field, value, reason) in [
        ("resource", json!("PRIVATE_OTHER"), "missing_grant"),
        ("account", json!("PRIVATE_OTHER"), "missing_grant"),
        ("operation", json!("teams.chat.read"), "missing_grant"),
        ("verified", json!(false), "unverified"),
        ("status", json!("expired"), "session_expired"),
        ("status", json!("denied"), "resource_denied"),
        ("scopes", json!(["ChatMessage.Read"]), "missing_scope"),
    ] {
        let mut grants = original.clone();
        grants["grants"][0][field] = value;
        save(&grant_file, &grants);
        denied(root, COLLECT, reason, 0);
    }
    save(&grant_file, &original);
    let config = root.join(CONFIG_FILE);
    let original = load(&config);
    for (field, value, reason) in [
        ("enabled", json!(false), "disabled"),
        ("capabilities", json!(["teams.chat.read"]), "not_declared"),
    ] {
        let mut doc = original.clone();
        doc["io"]["providers"]["mso"][field] = value;
        save(&config, &doc);
        denied(root, COLLECT, reason, 0);
    }
    let mut excluded = original;
    excluded["channels"]["managed"]["teams"]["exclude_teams"] = json!([case["source"]["team"]]);
    save(config, &excluded);
    denied(root, COLLECT, "excluded", 0);
    let mut args = manual(&case["source"]);
    args[3] = "calendar.write";
    denied(root, &args, "delegated", 0);
    args[3] = "PRIVATE_UNKNOWN";
    denied(root, &args, "unsupported", 0);
}

#[test]
fn basic_mail_and_partial_site_grants_cannot_read_bodies_or_files() {
    for (operation, scope) in [
        ("mail.read", "Mail.ReadBasic"),
        ("sharepoint.list", "Sites.Read.All"),
        ("sharepoint.download", "Files.Read.All"),
    ] {
        let dir = isolated(&[case(operation)]);
        let file = dir.path().join(GRANTS);
        let mut grants = load(&file);
        grants["grants"][0]["scopes"] = json!([scope]);
        save(file, &grants);
        denied(dir.path(), COLLECT, "missing_scope", 0);
    }
}

#[test]
fn runner_errors_are_redacted_and_leave_no_committed_source() {
    let case = case("session.read");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let input = page(root, &case["source"], "0");
    for reason in [
        "resource_denied",
        "session_expired",
        "runner",
        "output_limit",
        "timeout",
    ] {
        save(&input, &json!({"fake_error":reason}));
        let response = run(root, COLLECT, 1);
        assert_eq!(response["error"], reason);
        assert_eq!(response["launches"], 1);
        let result = &response["sources"][0];
        assert_eq!(result["error"], reason);
        assert_eq!(result["handles"], json!([]));
        assert!(!checkpoint(root, result).exists());
    }
    fs::write(&input, vec![b' '; 1024 * 1024 + 1]).unwrap();
    denied(root, COLLECT, "output_limit", 0);
    fs::File::create(&input)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    denied(root, COLLECT, "output_limit", 0);
}

#[test]
fn chat_indexes_match_the_independent_fixtures_and_replay_once() {
    for operation in ["session.read", "teams.chat.read", "teams.channel.read"] {
        let case = case(operation);
        let dir = isolated(std::slice::from_ref(&case));
        let root = dir.path();
        let args = ["collect", case["source"]["channel"].as_str().unwrap()];
        let response = run(root, &args, 0);
        let result = &response["sources"][0];
        check_envelopes(root, result, &case);
        assert_eq!(result["added"], result["count"]);
        assert_eq!(
            load(checkpoint(root, result))["cursor"]["schema"],
            "sync-cursor/v1"
        );
        let folder = if operation == "session.read" {
            "telegram"
        } else {
            "mso/teams"
        };
        let index = root
            .join("inbox/auto")
            .join(folder)
            .join(result["source"].as_str().unwrap())
            .join("_index.json");
        assert_eq!(load(&index), case["index"]);
        if let Some(files) = case["index"]["surfaces"][0]["files"].as_array() {
            for file in files {
                let artifact = load(index.parent().unwrap().join(file.as_str().unwrap()));
                assert!(artifact.is_array());
                if !file.as_str().unwrap().ends_with(".members.json") {
                    assert_eq!(artifact, case["rows"]);
                }
            }
        }
        let first = snapshot(root);
        let replay = run(root, &args, 0);
        assert_eq!(replay["sources"][0]["added"], 0);
        assert_eq!(snapshot(root), first);
        assert_eq!(load(index), case["index"]);
        assert!(!root.join("inbox/_state/index.jsonl").exists());
        assert!(!root.join("inbox/_state/sync-cursors.jsonl").exists());
    }
}

#[test]
fn edited_chat_rows_keep_their_native_ids_and_replay_the_new_selection() {
    for (operation, field) in [
        ("session.read", "/rows/0/text"),
        ("teams.channel.read", "/rows/0/body/content"),
    ] {
        let case = case(operation);
        let dir = isolated(std::slice::from_ref(&case));
        let root = dir.path();
        let file = page(root, &case["source"], "0");
        let original = run(root, COLLECT, 0);
        let handles = &original["sources"][0]["handles"];
        let stored = |handle: &Value| {
            load(
                root.join(STATE)
                    .join("artifacts")
                    .join(handle.as_str().unwrap())
                    .join("message.json"),
            )
        };
        let before = stored(&handles[0]);
        let mut input = load(&file);
        *input.pointer_mut(field).unwrap() = json!("SYNTHETIC_BODY edited");
        save(&file, &input);
        let edited = run(root, COLLECT, 0);
        let result = &edited["sources"][0];
        assert_eq!(result["added"], 1);
        assert_ne!(result["handles"][0], handles[0]);
        assert_eq!(result["handles"][1], handles[1]);
        let after = stored(&result["handles"][0]);
        assert_eq!(after["message"]["id"], before["message"]["id"]);
        assert_eq!(after["message"]["text"], "SYNTHETIC_BODY edited");
        assert_eq!(stored(&handles[0]), before);
        assert_eq!(run(root, COLLECT, 0)["sources"][0]["added"], 0);
        let committed = snapshot(&root.join("inbox"));
        input["rows"]
            .as_array_mut()
            .unwrap()
            .push(case["rows"][0].clone());
        save(file, &input);
        denied(root, COLLECT, "conflict", 1);
        assert_eq!(snapshot(&root.join("inbox")), committed);
    }
}

#[test]
fn teams_channel_window_keeps_only_the_old_root_needed_by_a_current_reply() {
    let case = load(recordings().join("chat/teams_channel_window.json"));
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let first = page(root, &case["source"], "0");
    let second = page(root, &case["source"], "1");
    let mut reply = load(&first);
    let mut parents = reply.clone();
    reply["next"] = json!("1");
    parents["token"] = json!("1");
    parents["rows"] = case["next_rows"].clone();
    save(first, &reply);
    save(&second, &parents);

    let response = run(root, COLLECT, 0);
    assert_eq!(response["launches"], 2);
    let result = &response["sources"][0];
    assert_eq!(result["added"], 2);
    check_envelopes(root, result, &case);
    let cursor = load(checkpoint(root, result));
    assert_eq!(cursor["cursor"]["messages_seen"], 2);
    assert_eq!(cursor["cursor"]["items_new"], 2);
    let folder = root
        .join("inbox/auto/mso/teams")
        .join(result["source"].as_str().unwrap());
    assert_eq!(load(folder.join("_index.json")), case["index"]);
    let name = case["index"]["surfaces"][0]["files"][0].as_str().unwrap();
    let graph = load(folder.join(name));
    let rows = graph.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&case["rows"][0]));
    assert!(rows.contains(&case["next_rows"][0]));

    let inbox = root.join("inbox");
    let committed = snapshot(&inbox);
    let replay = run(root, COLLECT, 0);
    assert_eq!(replay["launches"], 2);
    assert_eq!(replay["sources"][0]["added"], 0);
    assert_eq!(snapshot(&inbox), committed);

    // A previously saved parent cannot complete an invalid new recording.
    for (pointer, value, reason) in [
        ("/rows", json!([case["next_rows"][1]]), "incomplete"),
        (
            "/rows/0/channelIdentity/channelId",
            json!("PRIVATE_OTHER"),
            "invalid",
        ),
        (
            "/rows/0/createdDateTime",
            json!("2026-01-10T03:00:01Z"),
            "incomplete",
        ),
    ] {
        let mut changed = parents.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        save(&second, &changed);
        denied(root, COLLECT, reason, 2);
        assert_eq!(snapshot(&inbox), committed);
    }
    save(second, &parents);
    let plan = root.join("read.json");
    let mut earlier = load(&plan);
    earlier["now"] = json!("2026-01-10T11:59:59+09:00");
    save(plan, &earlier);
    let stale = run(root, COLLECT, 1);
    assert_eq!(stale["error"], "stale");
    assert!(stale["launches"].as_u64().unwrap() <= 2);
    assert_eq!(snapshot(&inbox), committed);
}

#[test]
fn malformed_chat_targets_and_oversized_config_are_rejected_before_the_lock() {
    for (operation, field, value, reason) in [
        ("teams.channel.read", "team", "team:bad", "invalid"),
        ("teams.chat.read", "team", "wrong", "invalid"),
        ("teams.chat.read", "resource", &"a".repeat(250), "unsafe"),
        ("session.read", "team", "wrong", "invalid"),
    ] {
        let mut case = case(operation);
        case["source"][field] = json!(value);
        let dir = isolated(&[case]);
        denied(dir.path(), COLLECT, reason, 0);
        assert!(!dir.path().join("inbox").exists());
    }
    let dir = isolated(&[case("session.read")]);
    fs::File::create(dir.path().join(CONFIG_FILE))
        .unwrap()
        .set_len(2 * 1024 * 1024 + 1)
        .unwrap();
    denied(dir.path(), COLLECT, "output_limit", 0);
    assert!(!dir.path().join("inbox").exists());
}

#[test]
fn partial_collection_retries_only_uncommitted_records() {
    let cases = [case("session.read"), case("teams.chat.read")];
    let dir = isolated(&cases);
    let root = dir.path();
    let input = page(root, &cases[1]["source"], "0");
    let original = load(&input);
    let mut first = original.clone();
    first["rows"] = json!([original["rows"][0]]);
    first["next"] = json!("1");
    save(&input, &first);
    let second = page(root, &cases[1]["source"], "1");
    save(&second, &json!({"fake_error":"resource_denied"}));
    let response = run(root, COLLECT, 1);
    assert_eq!(response["error"], "resource_denied");
    assert_eq!(response["launches"], 3);
    let sources = response["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    let good = sources.iter().find(|r| r["error"].is_null()).unwrap();
    let failed = sources
        .iter()
        .find(|r| r["error"] == "resource_denied")
        .unwrap();
    check_envelopes(root, good, &cases[0]);
    assert!(checkpoint(root, good).is_file());
    assert!(!checkpoint(root, failed).exists());
    assert_eq!(failed["handles"], json!([]));

    // Page 1 repeats the boundary row from page 0.
    let mut next = original;
    next["token"] = json!("1");
    save(second, &next);
    let retry = run(root, COLLECT, 0);
    assert_eq!(retry["launches"], 3);
    let results = retry["sources"].as_array().unwrap();
    let recovered = results
        .iter()
        .find(|r| r["source"] == failed["source"])
        .unwrap();
    check_envelopes(root, recovered, &cases[1]);
    assert_eq!(recovered["added"], 2);
    assert!(checkpoint(root, recovered).is_file());
    assert!(
        results
            .iter()
            .any(|r| r["source"] == good["source"] && r["added"] == 0)
    );
}

#[test]
fn incomplete_pages_and_clock_regression_preserve_the_last_checkpoint() {
    let case = case("session.read");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let file = page(root, &case["source"], "0");
    let original = load(&file);
    let response = run(root, COLLECT, 0);
    let cursor = checkpoint(root, &response["sources"][0]);
    let committed = load(&cursor);
    for (field, value) in [
        ("history", json!(false)),
        ("media", json!(false)),
        ("helper", json!("obsolete")),
        ("complete", json!(false)),
        ("preview", json!(true)),
        ("next", json!("0")),
        ("next", json!("missing")),
    ] {
        let mut doc = original.clone();
        doc[field] = value;
        save(&file, &doc);
        denied(root, COLLECT, "incomplete", 1);
        assert_eq!(load(&cursor), committed);
    }
    save(file, &original);
    let plan = root.join("read.json");
    let mut doc = load(&plan);
    doc["now"] = json!("2026-01-10T11:59:59+09:00");
    save(plan, &doc);
    assert_eq!(run(root, COLLECT, 1)["error"], "stale");
    assert_eq!(load(cursor), committed);
}

#[test]
fn two_collectors_and_selection_retries_produce_one_file_receipt_even_after_settlement() {
    let case = case("drive.download");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let first = command(root, COLLECT)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second = command(root, COLLECT).output().unwrap();
    let reports = [first.wait_with_output().unwrap(), second].map(|out| report(out, 0));
    let mut added = reports
        .each_ref()
        .map(|r| r["sources"][0]["added"].as_u64().unwrap());
    added.sort_unstable();
    assert_eq!(added, [0, 1]);
    let winning = reports
        .iter()
        .find(|r| r["sources"][0]["added"] == 1)
        .unwrap();
    let result = &winning["sources"][0];
    check_envelopes(root, result, &case);
    let handle = result["handles"][0].as_str().unwrap();
    let grants = root.join(GRANTS);
    let saved = load(&grants);
    fs::remove_file(&grants).unwrap();
    denied(root, &["stage", handle], "missing_grant", 0);
    save(&grants, &saved);
    let attachment = root
        .join(STATE)
        .join("artifacts")
        .join(handle)
        .join("attachment.bin");
    fs::write(&attachment, b"altered bytes").unwrap();
    denied(root, &["stage", handle], "digest", 0);
    let text = check(
        achan(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", root)
            .args(["stage", handle])
            .output()
            .unwrap(),
        1,
    );
    assert!(text.contains("digest") && text.contains("history"));
    assert!(!text.contains(handle) && !text.contains("attachment.bin"));
    assert!(!root.join("inbox/_state/index.jsonl").exists());
    fs::write(&attachment, b"fixture bytes").unwrap();
    // A broken terminal item refuses the write without naming the item.
    let terminal = root.join("inbox/items/done/PRIVATE_ITEM/manifest.yaml");
    fs::create_dir_all(terminal.parent().unwrap()).unwrap();
    fs::write(&terminal, "note: PRIVATE_NOTE: broken\n").unwrap();
    denied(root, &["stage", handle], "digest", 0);
    fs::remove_dir_all(root.join("inbox/items")).unwrap();
    let stage = || run(root, &["stage", handle], 0)["outcome"].clone();
    assert_eq!(stage(), "staged");
    assert_eq!(stage(), "replayed");
    let pending = root.join("inbox/items/pending");
    let mut items = fs::read_dir(&pending).unwrap();
    let item = items.next().unwrap().unwrap();
    assert!(items.next().is_none());
    let mut envelope = case["envelopes"][0].clone();
    envelope.as_object_mut().unwrap().remove("bytes");
    assert_eq!(load(item.path().join("raw/message.json")), envelope);
    assert_eq!(
        fs::read(item.path().join("raw/attachment.bin")).unwrap(),
        b"fixture bytes"
    );
    let done = root.join("inbox/items/done");
    fs::create_dir_all(&done).unwrap();
    fs::rename(item.path(), done.join(item.file_name())).unwrap();
    assert_eq!(stage(), "replayed");
    assert!(snapshot(&pending).is_empty());
    assert_eq!(
        fs::read_to_string(root.join("inbox/_state/index.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn blocked_history_cleanup_is_reported_without_failing_intake() {
    use sha2::{Digest, Sha256};
    let dir = isolated(&[case("tasks.list")]);
    let root = dir.path();
    let first = run(root, COLLECT, 0);
    assert!(first["sources"][0].get("cleanup").is_none());
    let file = checkpoint(root, &first["sources"][0]);
    // Grow the checkpoint past its inline limit, keeping its field order.
    let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let text = fs::read_to_string(&file).unwrap();
    let doc = load(&file);
    let mut receipts: std::collections::BTreeMap<String, String> =
        serde_json::from_value(doc["receipts"].clone()).unwrap();
    let old = format!("\"receipts\":{}", serde_json::to_string(&receipts).unwrap());
    receipts.extend((0..2048u32).map(|i| (hash(&i.to_be_bytes()), "b".repeat(64))));
    let new = format!("\"receipts\":{}", serde_json::to_string(&receipts).unwrap());
    let sum = |s: &str| format!("\"checksum\":\"{s}\"");
    assert!(text.contains(&old));
    let blank = text
        .replace(&old, &new)
        .replace(&sum(doc["checksum"].as_str().unwrap()), &sum(""));
    let grown = blank.replace(&sum(""), &sum(&hash(blank.as_bytes())));
    let history = file.with_extension("history");
    fs::create_dir(&history).unwrap();
    let other = "synthetic";
    // A valid page, but not in the encoding that the collector writes.
    let spaced = r#"{ "leaf": {} }"#;
    let added = "If all match, move aside any file that this tool did not write";
    for (name, bytes, cause, advice) in [
        ("PRIVATE_NOTE".to_owned(), other, "unsafe", "unknown files"),
        ("f".repeat(64), other, "mismatch", "Do not restore a backup"),
        // These names match their bytes.
        (hash(other.as_bytes()), other, "mismatch", added),
        (hash(spaced.as_bytes()), spaced, "mismatch", added),
    ] {
        let unknown = history.join(&name);
        fs::write(&unknown, bytes).unwrap();
        fs::write(&file, &grown).unwrap();
        let blocked = run(root, COLLECT, 0);
        assert_eq!(blocked["sources"][0]["cleanup"], cause);
        assert!(blocked["sources"][0].get("error").is_none());

        fs::write(&file, &grown).unwrap();
        let text = check(achan(root).args(COLLECT).output().unwrap(), 0);
        // The note may wrap at any space.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains(&format!("({cause})")) && text.contains(advice),
            "{text}"
        );
        assert!(!text.contains(&name) && !text.contains(".history"));
        fs::remove_file(unknown).unwrap();
    }
}

#[test]
fn cross_provider_pairing_preserves_both_mailboxes_and_requires_a_complete_pass() {
    let cases = [case("gmail.read"), case("mail.read"), case("session.read")];
    let dir = isolated(&cases);
    let root = dir.path();
    let response = run(root, COLLECT, 0);
    let pair = response["pairs"].as_array().unwrap();
    assert_eq!(pair.len(), 1);
    let handles = pair[0].as_array().unwrap();
    assert_eq!(handles.len(), 2);
    assert_ne!(handles[0], handles[1]);
    let mut envelopes = cases[..2]
        .iter()
        .map(|c| c["envelopes"][0].clone())
        .collect::<Vec<_>>();
    for handle in handles {
        let handle = handle.as_str().unwrap();
        assert!(handle.len() == 64 && handle.bytes().all(|b| b.is_ascii_hexdigit()));
        let saved = load(
            root.join(STATE)
                .join("artifacts")
                .join(handle)
                .join("message.json"),
        );
        let index = envelopes.iter().position(|e| e == &saved).unwrap();
        envelopes.swap_remove(index);
    }
    save(
        page(root, &cases[2]["source"], "0"),
        &json!({"fake_error":"runner"}),
    );
    let partial = run(root, COLLECT, 1);
    assert_eq!(partial["error"], "runner");
    assert_eq!(partial["pairs"], json!([]));
}

#[test]
fn recording_marker_and_resource_bindings_prevent_untrusted_inputs() {
    let case = case("drive.download");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let marker = root.join(".achan-read");
    fs::remove_file(&marker).unwrap();
    let before = snapshot(root);
    denied(root, COLLECT, "unsafe", 0);
    assert_eq!(snapshot(root), before);
    fs::write(marker, "achan-read/v1\n").unwrap();
    let input = page(root, &case["source"], "0");
    let original = load(&input);
    for field in ["account", "resource", "provider", "operation", "token"] {
        let mut doc = original.clone();
        doc[field] = json!("PRIVATE_OTHER");
        save(&input, &doc);
        denied(root, COLLECT, "invalid", 1);
    }
    let mut tampered = original;
    tampered["rows"][0]["bytes"][0] = json!(0);
    save(&input, &tampered);
    denied(root, COLLECT, "digest", 1);
    let text = check(
        achan(root)
            .env_clear()
            .env("HOME", root)
            .env("PATH", root)
            .args(COLLECT)
            .output()
            .unwrap(),
        1,
    );
    assert!(text.contains("download") && text.contains("retry") && !text.contains("history"));
    assert!(!root.join(STATE).join("artifacts").exists());
}

#[test]
fn matching_message_ids_in_one_mailbox_keep_both_native_records() {
    let mut gmail = case("gmail.read");
    for key in ["rows", "envelopes"] {
        let mut other = gmail[key][0].clone();
        if key == "rows" {
            other["id"] = json!("gmail-second");
        } else {
            other["message"]["id"] = json!("gmail-second");
        }
        gmail[key].as_array_mut().unwrap().push(other);
    }
    let dir = isolated(std::slice::from_ref(&gmail));
    let response = run(dir.path(), COLLECT, 0);
    let result = &response["sources"][0];
    assert_eq!(result["added"], 2);
    assert_ne!(result["handles"][0], result["handles"][1]);
    check_envelopes(dir.path(), result, &gmail);
    assert_eq!(response["pairs"], json!([]));
}

#[test]
fn comparing_independent_proofs_and_refusing_tampering_are_read_only() {
    for (operation, proof_name) in [
        ("session.read", "telegram"),
        ("teams.chat.read", "teams_chat"),
        ("teams.channel.read", "teams_channel"),
        ("drive.download", "drive"),
    ] {
        let case = case(operation);
        let dir = isolated(std::slice::from_ref(&case));
        let root = dir.path();
        let key = case["source"]["key"].as_str().unwrap();
        let args = ["compare", "--source", key];
        let proof = load(recordings().join(format!("proof/{proof_name}.json")));
        let mut reference = json!({"proof":proof,"envelopes":case["envelopes"]});
        if let Some(index) = case.get("index") {
            reference["index"] = index.clone();
        }
        let file = root.join("references").join(format!("{key}.json"));
        fs::create_dir(file.parent().unwrap()).unwrap();
        save(&file, &reference);
        let before = snapshot(root);
        let response = run(root, &args, 0);
        let result = &response["sources"][0];
        assert_eq!(result["source"], proof["scope"]);
        assert_eq!(result["handles"], proof["handles"]);
        assert_eq!(result["added"], 0);
        assert_eq!(snapshot(root), before);

        for pointer in [
            "/envelopes/0/message/id",
            "/proof/cursor/last_run_at",
            "/proof/handles/0",
            if proof_name == "drive" {
                "/proof/files/0"
            } else {
                "/index/message_count"
            },
        ] {
            let mut changed = reference.clone();
            *changed.pointer_mut(pointer).unwrap() = json!("PRIVATE_TAMPERED");
            save(&file, &changed);
            let before = snapshot(root);
            denied(root, &args, "mismatch", 1);
            assert_eq!(snapshot(root), before);
        }
    }
}

#[test]
fn explicit_source_keeps_its_grant_boundary_outside_managed_selection() {
    let case = case("drive.download");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let args = manual(&case["source"]);
    let mut settings = load(root.join(CONFIG_FILE));
    settings["channels"]["managed"] = json!({});
    settings["io"]["providers"]["gws"]["gws_binary"] = json!("PRIVATE_UNTRUSTED");
    save(root.join(CONFIG_FILE), &settings);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let canary = root.join("PRIVATE_UNTRUSTED");
        fs::write(&canary, "#!/bin/sh\n: > launched\nexit 87\n").unwrap();
        fs::set_permissions(&canary, fs::Permissions::from_mode(0o700)).unwrap();
    }
    denied(root, COLLECT, "excluded", 0);
    assert!(!root.join("inbox").exists());
    let result = run(root, &args, 0);
    let handle = result["sources"][0]["handles"][0].as_str().unwrap();
    assert_eq!(run(root, &["stage", handle], 0)["outcome"], "staged");
    assert!(!root.join("launched").exists());
    assert!(!checkpoint(root, &result["sources"][0]).exists());
    settings["io"]["providers"]["gws"]["enabled"] = json!(false);
    save(root.join(CONFIG_FILE), &settings);
    let before = snapshot(root);
    denied(root, &["stage", handle], "disabled", 0);
    assert_eq!(snapshot(root), before);
}

#[cfg(unix)]
#[test]
fn private_artifacts_and_source_pages_cannot_follow_links() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let case = case("drive.download");
    let dir = isolated(std::slice::from_ref(&case));
    let root = dir.path();
    let outside = tempfile::tempdir().unwrap();
    let file = page(root, &case["source"], "0");
    let other = outside.path().join("PRIVATE_PAGE");
    fs::rename(&file, &other).unwrap();
    symlink(&other, &file).unwrap();
    let before = snapshot(outside.path());
    denied(root, COLLECT, "unsafe", 0);
    assert_eq!(snapshot(outside.path()), before);
    fs::remove_file(&file).unwrap();
    fs::rename(&other, &file).unwrap();
    let result = run(root, COLLECT, 0);
    let handle = result["sources"][0]["handles"][0].as_str().unwrap();
    let private = root.join(STATE).join("artifacts").join(handle);
    let item = private.join("message.json");
    assert_eq!(fs::metadata(&item).unwrap().permissions().mode() & 0o077, 0);
    fs::rename(&item, &other).unwrap();
    symlink(&other, &item).unwrap();
    let before = snapshot(outside.path());
    denied(root, &["stage", handle], "unsafe", 0);
    denied(root, COLLECT, "unsafe", 1);
    assert_eq!(snapshot(outside.path()), before);
    assert!(!root.join("inbox/_state/index.jsonl").exists());
}
