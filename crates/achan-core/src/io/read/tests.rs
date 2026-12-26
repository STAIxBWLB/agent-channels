use super::*;
use std::{cell::Cell, fs};

pub(super) struct Replay<'a>(pub(super) &'a Path);
impl Runner for Replay<'_> {
    fn run(&self, plan: &ReadPlan<'_>) -> Result<Vec<u8>> {
        let lock = fs::File::open(self.0.join("inbox/_state/achan.lock")).unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        let expected = match plan.source() {
            "gws-drive-download" => ("gws", "drive.download"),
            "gws-tasks-list" => ("gws", "tasks.list"),
            "gws-gmail-read" => ("gws", "gmail.read"),
            "gws-gmail-attachment-download" => ("gws", "gmail.attachment_download"),
            "mso-mail-read" => ("mso", "mail.read"),
            "teams-chat" => ("mso", "teams.chat.read"),
            "teams-channel" => ("mso", "teams.channel.read"),
            "telegram" => ("telegram", "session.read"),
            _ => panic!("unexpected replay source"),
        };
        assert_eq!((plan.provider(), plan.operation()), expected);
        Ok(plan.input().to_vec())
    }
}

fn save(p: &Path, data: &Value) {
    fs::write(p, serde_json::to_vec(data).unwrap()).unwrap();
}

pub(super) fn fixture() -> tempfile::TempDir {
    fixture_for("drive.download")
}

pub(super) fn fixture_for(operation: &str) -> tempfile::TempDir {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/io/read/records/cases.json"
    ))
    .unwrap();
    let case = cases
        .iter()
        .find(|c| c["source"]["operation"] == operation)
        .unwrap();
    recorded_case(case)
}

fn recorded_case(case: &Value) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let source = &case["source"];
    let resource = &source["resource"];
    let operation = source["operation"].as_str().unwrap();
    let provider = source["provider"].as_str().unwrap();
    let group = if provider == "mso" { "teams" } else { provider };
    let scopes = match operation {
        "teams.chat.read" => json!(["ChatMessage.Read"]),
        "teams.channel.read" => json!(["ChannelMessage.Read.All"]),
        "mail.read" => json!(["Mail.Read", "Mail.ReadBasic"]),
        _ => json!([]),
    };
    let kind = if provider == "gws" { "file" } else { "message" };
    fs::write(root.join(".achan-read"), "achan-read/v1\n").unwrap();
    save(
        &root.join("workspace.config.yaml"),
        &json!({
            "inbox":{"root":"inbox","channels":{(provider):{"provider":provider,"kind":kind}}},
            "io":{"providers":{(provider):{"enabled":true,"capabilities":[operation]}}},
            "channels":{"managed":{(group):{"surfaces":[{"id":resource,"enabled":true}]}}}
        }),
    );
    save(
        &root.join("read.json"),
        &json!({"schema":"achan-read/v1","now":"2026-01-10T12:00:00+09:00",
        "window_days":7,"sources":[case["source"]]}),
    );
    save(
        &root.join("grants.json"),
        &json!({"schema":"achan-grants/v1","grants":[{
            "provider":provider,"account":"sample","operation":operation,"resource":resource,
            "team":source["team"],"scopes":scopes,"verified":true
        }]}),
    );
    let pages = root
        .join("pages")
        .join(case["source"]["key"].as_str().unwrap());
    fs::create_dir_all(&pages).unwrap();
    let mut page = json!({"schema":"achan-read-page/v1","provider":provider,
        "account":"sample","operation":operation,"resource":resource,
        "token":"0","next":null,"complete":true,"rows":case["rows"]});
    if provider == "telegram" {
        page["helper"] = json!("telegram-helper/v1");
        page["history"] = json!(true);
        page["media"] = json!(true);
    }
    save(&pages.join("0.json"), &page);
    tmp
}

#[test]
fn read_crash_after_each_publication_does_not_authorize_an_uncommitted_file() {
    for stop in ["message", "file", "binding", "index", "checkpoint"] {
        let dir = fixture();
        let root = dir.path();
        let runner = Replay(root);
        let reached = Cell::new(false);
        let interrupted = execute_checked(root, Mode::Managed("all"), &runner, |step| {
            if step == stop {
                reached.set(true);
                return Err(Error::Storage);
            }
            Ok(())
        })
        .unwrap();
        assert!(reached.get(), "{stop}");
        assert_eq!(interrupted.error, Some(Error::Storage));
        let state = root.join("inbox/_state/reads");
        let handle = fs::read_dir(state.join("artifacts"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap();
        let committed = stop == "checkpoint";
        assert_eq!(
            state
                .join(format!("{}.json", interrupted.sources[0].source))
                .exists(),
            committed
        );
        if !committed {
            assert!(stage(root, &handle).is_err());
            assert!(!state.parent().unwrap().join("index.jsonl").exists());
        }
        let resumed = collect(root, "all", &runner).unwrap();
        assert!(resumed.ok);
        assert_eq!(resumed.sources[0].added, usize::from(!committed));
        assert_eq!(collect(root, "all", &runner).unwrap().sources[0].added, 0);
        assert_eq!(stage(root, &handle).unwrap().outcome, Some("staged"));
        assert_eq!(stage(root, &handle).unwrap().outcome, Some("replayed"));
    }
}

#[test]
fn read_validates_whole_page_and_preserves_evidence_after_revocation_or_tampering() {
    let dir = fixture();
    let root = dir.path();
    let runner = Replay(root);
    let input = root.join("pages/gws-drive-download/0.json");
    let mut page: Value = load_json(&input).unwrap();
    let mut invalid = page["rows"][0].clone();
    invalid["id"] = json!("another");
    invalid["bytes"] = json!([1]);
    page["rows"].as_array_mut().unwrap().push(invalid);
    save(&input, &page);
    assert_eq!(
        collect(root, "all", &runner).unwrap().error,
        Some(Error::Incomplete)
    );
    assert!(!root.join("inbox/_state/reads").exists());
    page["rows"][1] = page["rows"][0].clone();
    save(&input, &page);
    let result = collect(root, "all", &runner).unwrap();
    assert_eq!(result.sources[0].count, 1);
    let handle = &result.sources[0].handles[0];
    let grants = root.join("grants.json");
    let grant = fs::read(&grants).unwrap();
    fs::remove_file(&grants).unwrap();
    assert_eq!(stage(root, handle).unwrap_err(), Error::MissingGrant);
    fs::write(grants, grant).unwrap();
    let file = root
        .join("inbox/_state/reads/artifacts")
        .join(handle)
        .join("attachment.bin");
    fs::write(file, b"changed bytes").unwrap();
    assert_eq!(stage(root, handle).unwrap_err(), Error::Digest);
    assert_eq!(
        collect(root, "all", &runner).unwrap().error,
        Some(Error::Digest)
    );
    assert!(!root.join("inbox/_state/index.jsonl").exists());
}

fn interrupted_scope(root: &Path, mode: Mode<'_>, stop: &str, occurrence: usize) -> String {
    let count = Cell::new(0);
    let report = execute_checked(root, mode, &Replay(root), |step| {
        if step == stop {
            count.set(count.get() + 1);
            if count.get() == occurrence {
                return Err(Error::Storage);
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(count.get(), occurrence, "{stop}");
    assert_eq!(report.error, Some(Error::Storage));
    assert!(report.sources[0].handles.is_empty());
    report.sources[0].source.clone()
}

#[test]
fn interrupted_chat_files_and_indexes_recover_before_selection_is_authorized() {
    let recordings = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/io/read");
    for (name, stop, occurrence) in [
        ("teams_chat", "teams_file", 1),
        ("teams_chat", "teams_file", 2),
        ("teams_channel", "teams_file", 1),
        ("teams_chat", "index", 1),
        ("teams_channel", "index", 1),
        ("telegram", "index", 1),
    ] {
        let case: Value = load_json(&recordings.join(format!("chat/{name}.json"))).unwrap();
        let proof: Value = load_json(&recordings.join(format!("proof/{name}.json"))).unwrap();
        let dir = recorded_case(&case);
        let root = dir.path();
        let scope = interrupted_scope(root, Mode::Managed("all"), stop, occurrence);
        assert_eq!(proof["scope"], scope);
        let state = root.join("inbox/_state/reads");
        let checkpoint = state.join(format!("{scope}.json"));
        let folder = if name == "telegram" {
            "telegram"
        } else {
            "mso/teams"
        };
        let base = root.join("inbox/auto").join(folder).join(&scope);
        let index = base.join("_index.json");
        let check_files = |complete: bool| {
            let indexed = complete || stop == "index";
            assert_eq!(index.exists(), indexed);
            if indexed {
                assert_eq!(load_json::<Value>(&index).unwrap(), case["index"]);
            }
            let files = &case["index"]["surfaces"][0]["files"];
            for (i, name) in files.as_array().into_iter().flatten().enumerate() {
                let name = name.as_str().unwrap();
                let path = base.join(name);
                assert_eq!(path.exists(), indexed || i < occurrence);
                if path.exists() {
                    let rows: Value = load_json(&path).unwrap();
                    if name.ends_with(".members.json") {
                        assert_eq!(
                            rows,
                            json!([
                                {"userId":"u1","displayName":"Fixture Member"},
                                {"userId":"u2","displayName":"Fixture Peer"}
                            ])
                        );
                    } else {
                        assert_eq!(rows, case["rows"]);
                    }
                }
            }
        };
        check_files(false);
        assert!(!checkpoint.exists());
        let handles = proof["handles"].as_array().unwrap();
        for handle in handles {
            assert_eq!(
                stage(root, handle.as_str().unwrap()).unwrap_err(),
                Error::Incomplete
            );
        }
        let ledger = root.join("inbox/_state/index.jsonl");
        assert!(!ledger.exists());

        for added in [handles.len(), 0] {
            let recovered = collect(root, "all", &Replay(root)).unwrap();
            assert!(recovered.ok);
            assert_eq!(recovered.sources[0].added, added);
            assert_eq!(json!(recovered.sources[0].handles), proof["handles"]);
            check_files(true);
            assert_eq!(
                load_json::<Value>(&checkpoint).unwrap()["cursor"],
                proof["cursor"]
            );
            let handle = handles[0].as_str().unwrap();
            let expected = if added == 0 { "replayed" } else { "staged" };
            assert_eq!(stage(root, handle).unwrap().outcome, Some(expected));
        }
        assert_eq!(fs::read_to_string(ledger).unwrap().lines().count(), 1);
    }
}

#[test]
fn revocation_between_pages_stops_the_next_call_and_holds_progress() {
    struct Revoke<'a>(&'a Path);
    impl Runner for Revoke<'_> {
        fn run(&self, plan: &ReadPlan<'_>) -> Result<Vec<u8>> {
            assert_eq!(plan.token(), "0");
            fs::remove_file(self.0.join("grants.json")).unwrap();
            let mut value: Value = serde_json::from_slice(plan.input()).unwrap();
            value["next"] = json!("1");
            Ok(serde_json::to_vec(&value).unwrap())
        }
    }
    let dir = fixture();
    let root = dir.path();
    let pages = root.join("pages/gws-drive-download");
    fs::copy(pages.join("0.json"), pages.join("1.json")).unwrap();
    let report = collect(root, "all", &Revoke(root)).unwrap();
    assert_eq!(report.error, Some(Error::MissingGrant));
    assert_eq!(report.launches, 1);
    assert!(!root.join("inbox/_state/reads").exists());
}

#[test]
fn unsafe_target_and_undeclared_access_launch_nothing() {
    let dir = fixture();
    let root = dir.path();
    let file = root.join("read.json");
    let valid: Value = load_json(&file).unwrap();
    for (field, value) in [
        ("key", "../elsewhere"),
        ("resource", "site; echo"),
        ("account", "--login /private"),
        ("slug", "."),
        ("operation", "request"),
    ] {
        let mut doc = valid.clone();
        doc["sources"][0][field] = json!(value);
        save(&file, &doc);
        let report = collect(root, "all", &Replay(root)).unwrap();
        assert!(!report.ok);
        assert_eq!(report.launches, 0);
        assert!(!root.join("inbox").exists());
    }
}

pub(super) fn tasks(root: &Path, managed: bool) -> Report {
    let runner = Replay(root);
    if managed {
        collect(root, "all", &runner)
    } else {
        read(root, "gws", "tasks.list", "gws-tasks-list", &runner)
    }
    .unwrap()
}

pub(super) fn change_task_status(root: &Path, status: &str) {
    let input = root.join("pages/gws-tasks-list/0.json");
    let mut page: Value = load_json(&input).unwrap();
    page["rows"][0]["data"]["status"] = json!(status);
    save(&input, &page);
}

#[test]
fn interrupted_first_artifact_cannot_pin_obsolete_task_bytes_across_read_modes() {
    for managed in [true, false] {
        let mode = if managed {
            Mode::Managed("all")
        } else {
            Mode::Manual("gws", "tasks.list", "gws-tasks-list")
        };
        for stop in ["message", "binding"] {
            for retry_managed in [managed, !managed] {
                let dir = fixture_for("tasks.list");
                let root = dir.path();
                let scope = interrupted_scope(root, mode, stop, 1);
                let state = root.join("inbox/_state/reads");
                let old = compare::digest((&scope, "record-1"));
                let file = state.join("artifacts").join(&old).join("message.json");
                let original: Value = load_json(&file).unwrap();
                assert_eq!(original["message"]["data"]["status"], "open");
                assert!(stage(root, &old).is_err());
                assert!(!root.join("inbox/_state/index.jsonl").exists());

                change_task_status(root, "completed");
                let resumed = tasks(root, retry_managed);
                assert_eq!(resumed.error, None, "{managed} {stop} {retry_managed}");
                assert_eq!(resumed.sources[0].added, 1);
                let handle = &resumed.sources[0].handles[0];
                if handle != &old {
                    assert!(stage(root, &old).is_err());
                }
                assert_eq!(stage(root, handle).unwrap().outcome, Some("staged"));
                let mut items = fs::read_dir(root.join("inbox/items/pending")).unwrap();
                let raw = items
                    .next()
                    .unwrap()
                    .unwrap()
                    .path()
                    .join("raw/message.json");
                let selected: Value = load_json(&raw).unwrap();
                assert_eq!(selected["message"]["id"], "record-1");
                assert_eq!(selected["message"]["data"]["status"], "completed");
                assert!(items.next().is_none());
                let replay = tasks(root, retry_managed);
                assert!(replay.ok);
                assert_eq!(replay.sources[0].added, 0);
                assert_eq!(replay.sources[0].handles, resumed.sources[0].handles);
                assert_eq!(stage(root, handle).unwrap().outcome, Some("replayed"));
            }
        }
    }
}

#[test]
fn task_status_updates_preserve_both_versions_but_stage_the_native_item_once() {
    for managed in [true, false] {
        let dir = fixture_for("tasks.list");
        let root = dir.path();
        let first = tasks(root, managed);
        assert!(first.ok);
        let old = &first.sources[0].handles[0];
        let state = root.join("inbox/_state/reads");
        let message = |handle: &str| state.join("artifacts").join(handle).join("message.json");
        let original = fs::read(message(old)).unwrap();

        change_task_status(root, "completed");
        let updated = tasks(root, managed);
        assert_eq!(updated.error, None);
        let new = &updated.sources[0].handles[0];
        assert_ne!(old, new);
        assert_eq!(updated.sources[0].added, 1);
        assert_eq!(fs::read(message(old)).unwrap(), original);
        for (handle, status) in [(old, "open"), (new, "completed")] {
            let doc: Value = load_json(&message(handle)).unwrap();
            assert_eq!(doc["message"]["id"], "record-1");
            assert_eq!(doc["message"]["data"]["status"], status);
        }
        let again = tasks(root, managed);
        assert!(again.ok);
        assert_eq!(again.sources[0].handles, updated.sources[0].handles);
        assert_eq!(again.sources[0].added, 0);
        let cursor = state.join(format!("{}.json", first.sources[0].source));
        assert_eq!(cursor.exists(), managed);
        if managed {
            let index = root
                .join("inbox/auto/gws")
                .join(&first.sources[0].source)
                .join("_index.json");
            assert_eq!(load_json::<Value>(&index).unwrap()["handles"], json!([new]));
            let checkpoint: Value = load_json(&cursor).unwrap();
            assert_eq!(checkpoint["receipts"].as_object().unwrap().len(), 2);
        }

        // Exercise both selection orders, including the prior receipt after refresh.
        let (a, b) = if managed { (old, new) } else { (new, old) };
        assert_eq!(stage(root, a).unwrap().outcome, Some("staged"));
        assert_eq!(stage(root, b).unwrap().outcome, Some("replayed"));
        let ledger = fs::read_to_string(root.join("inbox/_state/index.jsonl")).unwrap();
        assert_eq!(ledger.lines().count(), 1);
        assert_eq!(
            fs::read_dir(root.join("inbox/items/pending"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn a_new_edit_checks_the_latest_version_even_across_read_modes() {
    let dir = fixture_for("tasks.list");
    let root = dir.path();
    let original = tasks(root, true);
    let source = &original.sources[0];
    let state = root.join("inbox/_state/reads");
    let checkpoint = state.join(format!("{}.json", source.source));
    let first = fs::read(&checkpoint).unwrap();

    change_task_status(root, "completed");
    let edited = tasks(root, false);
    let handle = &edited.sources[0].handles[0];
    assert_ne!(handle, &source.handles[0]);
    assert_eq!(fs::read(&checkpoint).unwrap(), first);
    let message = state.join("artifacts").join(handle).join("message.json");
    let saved = fs::read(&message).unwrap();
    fs::write(&message, b"{}").unwrap();
    change_task_status(root, "archived");
    assert_eq!(tasks(root, true).error, Some(Error::Digest));
    assert_eq!(fs::read(&checkpoint).unwrap(), first);
    fs::write(&message, saved).unwrap();

    change_task_status(root, "completed");
    let same = tasks(root, true);
    assert_eq!(same.sources[0].handles, edited.sources[0].handles);
    change_task_status(root, "open");
    let reverted = tasks(root, true);
    assert_eq!(reverted.sources[0].handles, source.handles);
    assert_eq!(reverted.sources[0].added, 0);
    assert_eq!(fs::read_dir(state.join("artifacts")).unwrap().count(), 2);
}

#[test]
fn changed_task_does_not_hide_tampering_or_bypass_revocation() {
    for managed in [true, false] {
        let dir = fixture_for("tasks.list");
        let root = dir.path();
        let first = tasks(root, managed);
        let source = &first.sources[0];
        let old = &source.handles[0];
        let state = root.join("inbox/_state/reads");
        let checkpoint = if managed {
            state.clone()
        } else {
            state.join("manual")
        }
        .join(format!("{}.json", source.source));
        let index = root
            .join("inbox/auto/gws")
            .join(&source.source)
            .join("_index.json");
        let before = fs::read(&checkpoint).unwrap();
        let prior_index = fs::read(&index).ok();
        assert_eq!(prior_index.is_some(), managed);
        change_task_status(root, "completed");
        let grants = root.join("grants.json");
        let grant = fs::read(&grants).unwrap();
        fs::remove_file(&grants).unwrap();
        let denied = tasks(root, managed);
        assert_eq!(denied.error, Some(Error::MissingGrant));
        assert_eq!(denied.launches, 0);
        assert_eq!(stage(root, old).unwrap_err(), Error::MissingGrant);
        fs::write(grants, grant).unwrap();

        let artifacts = state.join("artifacts");
        let stored = artifacts.join(old).join("message.json");
        let mut forged: Value = load_json(&stored).unwrap();
        forged["message"]["data"]["status"] = json!("forged");
        save(&stored, &forged);
        assert_eq!(stage(root, old).unwrap_err(), Error::Digest);
        assert_eq!(tasks(root, managed).error, Some(Error::Digest));
        assert_eq!(fs::read(&checkpoint).unwrap(), before);
        assert_eq!(fs::read(&index).ok(), prior_index);
        assert_eq!(fs::read_dir(artifacts).unwrap().count(), 1);
        assert!(!root.join("inbox/_state/index.jsonl").exists());
    }
}

/// A collected message whose IDs carry upper case, ready to stage.
fn collected_mail(provider: &str) -> (tempfile::TempDir, String) {
    collected(provider, json!("<Sample.A@Fixture.Invalid>"))
}

fn collected(provider: &str, message_id: Value) -> (tempfile::TempDir, String) {
    let (operation, source) = match provider {
        "gws" => ("gmail.read", "gws-gmail-read"),
        _ => ("mail.read", "mso-mail-read"),
    };
    let dir = fixture_for(operation);
    let root = dir.path();
    let input = root.join("pages").join(source).join("0.json");
    let mut page: Value = load_json(&input).unwrap();
    page["rows"][0]["id"] = json!("NativeId1");
    page["rows"][0]["internet_message_id"] = message_id;
    save(&input, &page);
    let report = read(root, provider, operation, source, &Replay(root)).unwrap();
    let handle = report.sources[0].handles[0].clone();
    (dir, handle)
}

/// Record `key` the way the incumbent collector or a person would.
fn record(root: &Path, place: &str, name: &str, key: &str) {
    if let "receipt" | "status" = place {
        let row = if place == "receipt" {
            json!({"schema":"inbox-receipt/v1","event":"intake","item_id":name,
                "channel":"other","provider":"other","dedupe_key":key})
        } else {
            json!({"ts":"2026-01-10T12:00:00+09:00","status":"done","channel":"other","item_id":name,
                "provider":"other","dedupe_key":key})
        };
        let log = root.join("inbox/_state/index.jsonl");
        let mut rows = fs::read_to_string(&log).unwrap_or_default();
        rows.push_str(&format!("{row}\n"));
        return fs::write(log, rows).unwrap();
    }
    let item = root.join("inbox/items").join(place).join(name);
    fs::create_dir_all(&item).unwrap();
    save(
        &item.join("manifest.yaml"),
        &json!({"schema":"inbox-item/v1","id":name,"status":place,"channel":"other",
            "provider":"other","kind":"message","received_at":"2026-01-10T12:00:00+09:00",
            "dedupe_key":key,"files":[]}),
    );
}

fn intake(root: &Path) -> (usize, String) {
    let items = fs::read_dir(root.join("inbox/items/pending")).map_or(0, Iterator::count);
    let log = fs::read_to_string(root.join("inbox/_state/index.jsonl")).unwrap_or_default();
    (items, log)
}

#[test]
fn mail_recorded_under_another_collectors_key_is_not_staged_again() {
    const FORMS: &[(&str, &str)] = &[
        ("gws", "gws:sample.a@fixture.invalid"),
        ("gws", "mso:sample.a@fixture.invalid"),
        ("gws", "message-id:<Sample.A@Fixture.Invalid>"),
        ("gws", "msgid:< sample.a@FIXTURE.invalid >"),
        ("gws", "gws:NativeId1"),
        ("gws", "gmail:NativeId1"),
        ("mso", "gws:sample.a@fixture.invalid"),
        ("mso", "mso:NativeId1"),
    ];
    for (provider, key) in FORMS {
        for place in ["pending", "done", "receipt"] {
            let (dir, handle) = collected_mail(provider);
            let root = dir.path();
            record(root, place, "recorded", key);
            let before = intake(root);
            let report = stage(root, &handle).unwrap();
            assert_eq!(report.outcome, Some("replayed"), "{key} in {place}");
            assert_eq!(intake(root), before, "{key} in {place}");
        }
        // A status row alone contradicts the write without proving intake.
        let (dir, handle) = collected_mail(provider);
        record(dir.path(), "status", "recorded", key);
        let before = intake(dir.path());
        assert_eq!(stage(dir.path(), &handle).unwrap_err(), Error::Conflict);
        assert_eq!(intake(dir.path()), before);
        record(dir.path(), "done", "settled", key);
        let report = stage(dir.path(), &handle).unwrap();
        assert_eq!(report.outcome, Some("replayed"), "{key}");
    }
}

#[test]
fn mail_without_a_message_id_is_compared_by_its_native_id() {
    for (provider, key, outcome) in [
        ("gws", "gws:NativeId1", "replayed"),
        ("gws", "gmail:NativeId1", "replayed"),
        ("mso", "mso:NativeId1", "replayed"),
        ("gws", "gws:sample.a@fixture.invalid", "staged"),
        ("mso", "mso:sample.a@fixture.invalid", "staged"),
    ] {
        let (dir, handle) = collected(provider, Value::Null);
        let root = dir.path();
        record(root, "done", "recorded", key);
        let before = intake(root);
        let report = stage(root, &handle).unwrap();
        assert_eq!(report.outcome, Some(outcome), "{key}");
        assert_eq!(intake(root) == before, outcome == "replayed", "{key}");
    }
}

#[test]
fn a_key_of_another_message_does_not_stop_mail() {
    for (provider, key) in [
        ("gws", "gws:nativeid1"),
        ("gws", "gmail:nativeid1"),
        ("gws", "mso:NativeId1"),
        ("gws", "message-id:NativeId1"),
        ("gws", "sample.a@fixture.invalid"),
        ("gws", "telegram:sample.a@fixture.invalid"),
        ("gws", "gmail-thread:thread-2"),
        ("mso", "gmail:NativeId1"),
        ("mso", "gmail-thread:thread-1"),
    ] {
        for place in ["pending", "done", "receipt", "status"] {
            let (dir, handle) = collected_mail(provider);
            record(dir.path(), place, "recorded", key);
            let report = stage(dir.path(), &handle).unwrap();
            assert_eq!(report.outcome, Some("staged"), "{key} in {place}");
        }
    }
}

#[test]
fn a_thread_key_holds_mail_unless_a_message_key_settles_it() {
    let thread = "gmail-thread:thread-1";
    for place in ["pending", "done", "receipt", "status"] {
        let (dir, handle) = collected_mail("gws");
        let root = dir.path();
        record(root, place, "a-thread", thread);
        let before = intake(root);
        assert_eq!(stage(root, &handle).unwrap_err(), Error::Conflict);
        assert_eq!(intake(root), before, "{place}");
        // Several message keys agree, wherever they are recorded.
        record(root, "done", "b-message", "gmail:NativeId1");
        record(root, "done", "c-message", "gws:sample.a@fixture.invalid");
        let report = stage(root, &handle).unwrap();
        assert_eq!(report.outcome, Some("replayed"), "{place}");
        assert_eq!(intake(root), before, "{place}");
    }
}

#[test]
fn mail_already_published_recovers_its_receipt_beside_another_key() {
    let (dir, handle) = collected_mail("gws");
    let root = dir.path();
    assert_eq!(stage(root, &handle).unwrap().outcome, Some("staged"));
    let log = root.join("inbox/_state/index.jsonl");
    fs::remove_file(&log).unwrap();
    record(root, "done", "recorded", "gmail:NativeId1");
    assert_eq!(stage(root, &handle).unwrap().outcome, Some("staged"));
    let (items, rows) = intake(root);
    assert_eq!((items, rows.lines().count()), (1, 1));
}

#[test]
fn only_mail_is_compared_with_other_keys() {
    for key in ["gws:record-1", "gmail:record-1"] {
        let dir = fixture_for("tasks.list");
        let root = dir.path();
        let report = tasks(root, false);
        record(root, "done", "recorded", key);
        let handle = &report.sources[0].handles[0];
        assert_eq!(stage(root, handle).unwrap().outcome, Some("staged"));
    }
    // An attachment is a file. The key of its message does not cover it, and
    // its own ID is not compared as if it were one of a message.
    for (prefix, id) in ["gmail", "gws"]
        .into_iter()
        .flat_map(|prefix| [Some("gmail-1"), Some("part-1"), None].map(|id| (prefix, id)))
    {
        let operation = "gmail.attachment_download";
        let dir = fixture_for(operation);
        let root = dir.path();
        let source = "gws-gmail-attachment-download";
        let report = read(root, "gws", operation, source, &Replay(root)).unwrap();
        let handle = &report.sources[0].handles[0];
        let artifact = root.join("inbox/_state/reads/artifacts").join(handle);
        let saved: Value = load_json(&artifact.join("message.json")).unwrap();
        let own = saved["message"]["id"].as_str().unwrap();
        assert!(own.starts_with("sha256:"));
        record(
            root,
            "done",
            "recorded",
            &format!("{prefix}:{}", id.unwrap_or(own)),
        );
        assert_eq!(stage(root, handle).unwrap().outcome, Some("staged"));
    }
}
