use super::*;
use std::{cell::Cell, fs};

struct Replay<'a>(&'a Path);
impl Runner for Replay<'_> {
    fn run(&self, plan: &ReadPlan<'_>) -> Result<Vec<u8>> {
        let lock = fs::File::open(self.0.join("inbox/_state/achan.lock")).unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        let operation = match plan.source() {
            "gws-drive-download" => "drive.download",
            "gws-tasks-list" => "tasks.list",
            _ => panic!("unexpected replay source"),
        };
        assert_eq!((plan.provider(), plan.operation()), ("gws", operation));
        Ok(plan.input().to_vec())
    }
}

fn save(p: &Path, data: &Value) {
    fs::write(p, serde_json::to_vec(data).unwrap()).unwrap();
}

fn fixture() -> tempfile::TempDir {
    fixture_for("drive.download")
}

fn fixture_for(operation: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/io/read/records/cases.json"
    ))
    .unwrap();
    let case = cases
        .iter()
        .find(|c| c["source"]["operation"] == operation)
        .unwrap();
    let resource = &case["source"]["resource"];
    fs::write(root.join(".achan-read"), "achan-read/v1\n").unwrap();
    save(
        &root.join("workspace.config.yaml"),
        &json!({
            "inbox":{"root":"inbox","channels":{"gws":{"provider":"gws","kind":"file"}}},
            "io":{"providers":{"gws":{"enabled":true,"capabilities":[operation]}}},
            "channels":{"managed":{"gws":{"surfaces":[{"id":resource,"enabled":true}]}}}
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
            "provider":"gws","account":"sample","operation":operation,"resource":resource,
            "scopes":[],"verified":true
        }]}),
    );
    let pages = root
        .join("pages")
        .join(case["source"]["key"].as_str().unwrap());
    fs::create_dir_all(&pages).unwrap();
    save(
        &pages.join("0.json"),
        &json!({"schema":"achan-read-page/v1","provider":"gws",
        "account":"sample","operation":operation,"resource":resource,
        "token":"0","next":null,"complete":true,"rows":case["rows"]}),
    );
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

fn tasks(root: &Path, managed: bool) -> Report {
    let runner = Replay(root);
    if managed {
        collect(root, "all", &runner)
    } else {
        read(root, "gws", "tasks.list", "gws-tasks-list", &runner)
    }
    .unwrap()
}

fn change_task_status(root: &Path, status: &str) {
    let input = root.join("pages/gws-tasks-list/0.json");
    let mut page: Value = load_json(&input).unwrap();
    page["rows"][0]["data"]["status"] = json!(status);
    save(&input, &page);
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
