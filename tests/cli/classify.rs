use super::request::Fixture;
use super::*;
use serde_json::json;

const MARK: &str = "PRIVATE_MARK";
const LABELS: &str = "inbox/_state/shadow-labels.jsonl";
const RECEIPTS: &str = "inbox/_state/index.jsonl";
const WEEK: [&str; 2] = ["2026-01-05T00:00:00Z", "2026-01-12T00:00:00Z"];

fn receipt(item: &str, event: &str, classification: &str, ts: &str) -> Value {
    json!({
        "schema":"inbox-receipt/v1", "event":event, "status":"done", "ts":ts,
        "item_id":format!("{MARK}-{item}"), "classification":classification,
        "note":MARK, "dest":MARK
    })
}

fn label(item: &str, label: &str, at: &str) -> Value {
    json!({
        "schema":"inbox-shadow-label/v1", "item_id":format!("{MARK}-{item}"),
        "label":label, "at":at
    })
}

fn write(root: &Path, file: &str, rows: &[Value]) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
    fs::write(path, text).unwrap();
}

/// Run a report in both forms and check that the workspace is untouched.
fn run(root: &Path, period: [&str; 2], code: i32) -> Value {
    let before = snapshot(root);
    let args = [
        "classify", "report", "--since", period[0], "--until", period[1],
    ];
    let human = check(achan(root).args(args).output().unwrap(), code);
    let text = check(achan(root).args(args).arg("--json").output().unwrap(), code);
    for output in [&human, &text] {
        assert!(!output.contains(MARK), "private text in the report");
        assert!(!output.contains("ideation"), "label outside the set");
    }
    assert_eq!(before, snapshot(root));
    serde_json::from_str(&text).unwrap()
}

fn report(root: &Path, period: [&str; 2]) -> Value {
    let value = run(root, period, 0);
    assert_eq!(value["ok"], true);
    value["report"].clone()
}

fn refused(root: &Path, cause: &str) {
    let value = run(root, WEEK, 1);
    let error = value["error"].as_str().unwrap();
    assert!(error.contains(cause), "{error}");
}

fn agreeing(root: &Path) {
    write(
        root,
        RECEIPTS,
        &[receipt("a", "route", "info", "2026-01-06T00:00:00Z")],
    );
    write(root, LABELS, &[label("a", "info", "2026-01-05T00:00:00Z")]);
}

#[test]
fn report_counts_each_label_and_every_item_left_out() {
    let tmp = fixture();
    let root = tmp.path();
    let day = "2026-01-06T00:00:00Z";
    let early = "2026-01-05T00:00:00Z";
    let mut undated = receipt("undated", "route", "info", day);
    undated.as_object_mut().unwrap().remove("ts");
    write(
        root,
        RECEIPTS,
        &[
            receipt("agree", "route", "action", day),
            receipt("closed", "close", "info", day),
            receipt("noise", "reject", "noise", day),
            receipt("differ", "route", "action", day),
            // Offsets are compared as instants. This is inside the period.
            receipt("offset", "route", "schedule", "2026-01-05T09:00:00+09:00"),
            receipt("wide-shadow", "route", "info", day),
            receipt("wide-reference", "route", "ideation", day),
            receipt("wide-both", "route", "ideation", day),
            receipt("none", "route", "info", day),
            receipt("late", "route", "info", day),
            receipt("conflict", "route", "info", day),
            receipt("repeat", "route", "info", day),
            // The later routing decision wins, whatever the line order.
            receipt("again", "route", "noise", "2026-01-08T00:00:00Z"),
            receipt("again", "route", "action", day),
            receipt("next", "route", "info", WEEK[1]),
            receipt("before", "route", "info", "2026-01-04T23:59:59Z"),
            receipt("copy", "duplicate", "info", day),
            receipt("agent", "process", "info", day),
            undated,
            // Neither row names both an item and a classification.
            json!({"event":"route","item_id":MARK,"ts":day}),
            json!({"event":"route","classification":"info","ts":day}),
        ],
    );
    write(
        root,
        LABELS,
        &[
            label("agree", "action", early),
            label("closed", "info", early),
            label("noise", "noise", early),
            label("differ", "info", early),
            label("offset", "schedule", "2026-01-04T00:00:00Z"),
            label("wide-shadow", "ideation", early),
            label("wide-reference", "info", early),
            label("wide-both", "ideation", early),
            label("late", "info", day),
            label("conflict", "info", early),
            label("conflict", "noise", early),
            label("repeat", "info", early),
            label("repeat", "info", early),
            // A later row that only repeats the outcome is ignored.
            label("repeat", "noise", "2026-01-07T00:00:00Z"),
            label("again", "noise", early),
            label("next", "info", early),
            label("before", "info", "2026-01-01T00:00:00Z"),
            label("waiting", "info", early),
            label("copy", "info", early),
        ],
    );
    let result = report(root, WEEK);
    let mut counts = result.clone();
    let id = counts.as_object_mut().unwrap().remove("id").unwrap();
    assert!(id.as_str().unwrap().starts_with("sha256:"));
    assert_eq!(
        counts,
        json!({
            "since":WEEK[0], "until":WEEK[1], "live":false,
            "labels":{
                "action":{"shadow":1,"reference":2,"agreed":1},
                "schedule":{"shadow":1,"reference":1,"agreed":1},
                "info":{"shadow":4,"reference":3,"agreed":2},
                "noise":{"shadow":2,"reference":2,"agreed":2}
            },
            "compared":10, "agreed":6, "outside_shadow":2, "outside_reference":2,
            "unlabelled":1, "late":1, "conflicting":1, "unrouted":3, "undated":1
        })
    );
    // The same period in another offset is the same report.
    let offset = ["2026-01-05T09:00:00+09:00", "2026-01-12T09:00:00+09:00"];
    assert_eq!(report(root, offset), result);
}

#[test]
fn missing_files_and_refused_input() {
    let tmp = fixture();
    let root = tmp.path();
    assert_eq!(report(root, WEEK)["compared"], 0);
    agreeing(root);
    let valid = label("a", "info", WEEK[0]);
    let with = |key: &str, value: Value| {
        let mut row = valid.clone();
        row[key] = value;
        row.to_string()
    };
    for bad in [
        MARK.to_owned(),
        "[]".to_owned(),
        with("schema", json!("inbox-receipt/v1")),
        with("item_id", json!(" ")),
        with("label", json!("")),
        with("label", json!(1)),
        with("at", json!("2026-01-05")),
        with("text", json!(MARK)),
        valid.to_string().replacen('{', r#"{"label":"noise","#, 1),
    ] {
        fs::write(root.join(LABELS), format!("{valid}\n{bad}\n")).unwrap();
        let value = run(root, WEEK, 1);
        assert_eq!(value["ok"], false);
        assert!(value["error"].as_str().unwrap().contains("shadow labels"));
    }
    write(root, LABELS, &[valid]);
    for period in [
        [WEEK[1], WEEK[0]],
        [WEEK[0], WEEK[0]],
        ["2026-01-05", WEEK[1]],
        [MARK, WEEK[1]],
    ] {
        let value = run(root, period, 1);
        assert!(value["error"].as_str().unwrap().contains("--since"));
    }
    for args in [
        &["classify"][..],
        &["classify", "report"],
        &["classify", "report", "--since", WEEK[0]],
    ] {
        check(achan(root).args(args).output().unwrap(), 2);
    }
    let help = check(
        achan(root)
            .args(["classify", "report", "--help"])
            .output()
            .unwrap(),
        0,
    );
    assert!(help.contains("--since <time>"));
    assert!(help.lines().all(|line| line.len() <= 80));
}

#[cfg(unix)]
#[test]
fn linked_labels_are_refused() {
    let tmp = fixture();
    let root = tmp.path();
    agreeing(root);
    fs::rename(root.join(LABELS), root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join(LABELS)).unwrap();
    refused(root, "regular file");
    fs::remove_file(root.join(LABELS)).unwrap();
    fs::hard_link(root.join("elsewhere"), root.join(LABELS)).unwrap();
    refused(root, "regular file");
}

#[test]
fn unusable_label_files_name_their_cause() {
    let tmp = fixture();
    let root = tmp.path();
    agreeing(root);
    let path = root.join(LABELS);
    fs::File::create(&path)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    refused(root, "64 MiB");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    refused(root, "regular file");
}

#[test]
fn label_file_name_is_reserved_in_any_case() {
    for key in ["receipts", "cursors"] {
        for name in ["shadow-labels.jsonl", "Shadow-Labels.JSONL"] {
            let tmp = fixture();
            let root = tmp.path();
            let line = format!("    {key}: _state/{name}\n");
            let config = if key == "receipts" {
                CONFIG.replace("    receipts: _state/index.jsonl\n", &line)
            } else {
                CONFIG.replace("  naming:\n", &format!("{line}  naming:\n"))
            };
            assert!(config.contains(&line));
            fs::write(root.join("workspace.config.yaml"), config).unwrap();
            refused(root, "configuration");
        }
    }
}

#[test]
fn existing_commands_ignore_shadow_labels() {
    // These POSIX zones need no time zone data and are 26 hours apart, so on Unix
    // their dates always differ.
    let outputs = |labels: Option<&str>, zone: &str| {
        let f = Fixture::new();
        f.populate();
        let root = f.work.path();
        let config = root.join("workspace.config.yaml");
        let text = fs::read_to_string(&config).unwrap();
        assert!(text.contains("{date}-"));
        fs::write(config, text.replace("{date}-", "")).unwrap();
        if let Some(text) = labels {
            fs::write(root.join(LABELS), text).unwrap();
        }
        let mut seen = Vec::new();
        for args in [
            &["status", "--json"][..],
            &["status", "--channels", "--json"],
            &["doctor", "--json"],
            &["doctor", "--receipts", "--json"],
            &["drop", "import", SECRET, "--channel", "incoming", "--json"],
            &["status", "--json"],
        ] {
            let out = achan(root).env("TZ", zone).args(args).output().unwrap();
            seen.push((out.status.code(), out.stdout, out.stderr));
        }
        assert_eq!(
            fs::read_to_string(root.join(LABELS)).ok().as_deref(),
            labels
        );
        // Receipts carry the import time, so compare names and row counts.
        let files: Vec<_> = snapshot(&root.join("inbox"))
            .into_keys()
            .filter(|path| !path.ends_with("shadow-labels.jsonl"))
            .map(|path| path.strip_prefix(root).unwrap().to_owned())
            .collect();
        let rows = fs::read_to_string(root.join(RECEIPTS))
            .unwrap()
            .lines()
            .count();
        (seen, files, rows)
    };
    let absent = outputs(None, "AAA12");
    assert!(absent.0.iter().all(|(code, _, _)| *code == Some(0)));
    let valid = json!({
        "schema":"inbox-shadow-label/v1", "item_id":"PRIVATE_ITEM",
        "label":"noise", "at":"2026-01-02T03:04:05Z"
    })
    .to_string();
    assert_eq!(absent, outputs(Some(&valid), "AAA-14"));
    assert_eq!(absent, outputs(Some("not json"), "AAA12"));
}

#[test]
fn live_needs_an_owner_record_that_names_this_report() {
    let f = Fixture::new();
    let root = f.work.path();
    agreeing(root);
    let mut number = 0;
    let mut record = |content: &str| {
        number += 1;
        let mut doc = request::status_document(&format!("live-{number}"));
        doc["content"] = json!(content);
        doc["fingerprint"] = json!(request::fingerprint(content));
        f.sign(&doc, "owner", request::NAMESPACE);
        check(f.command(request::FILE).output().unwrap(), 0);
    };
    let approve = |report: &Value| format!("classify live {}", report["id"].as_str().unwrap());
    let first = report(root, WEEK);
    assert_eq!(first["live"], false);

    // Other signed content, including the bare ID, does not turn it on.
    record("classify live");
    record(first["id"].as_str().unwrap());
    assert_eq!(report(root, WEEK)["live"], false);

    // Named, but short, unfinished or without a compared item.
    for period in [
        [WEEK[0], "2026-01-11T23:59:59Z"],
        [WEEK[0], "2999-01-01T00:00:00Z"],
        ["2025-01-01T00:00:00Z", "2025-02-01T00:00:00Z"],
    ] {
        let other = report(root, period);
        record(&approve(&other));
        assert_eq!(report(root, period), other);
        assert_eq!(other["live"], false);
    }

    record(&approve(&first));
    let live = report(root, WEEK);
    assert_eq!(live["live"], true);
    assert_eq!(live["id"], first["id"]);
    // A receipt after the period leaves the reviewed report as it was.
    let mut rows = vec![
        receipt("a", "route", "info", "2026-01-06T00:00:00Z"),
        receipt("a", "route", "noise", WEEK[1]),
    ];
    write(root, RECEIPTS, &rows);
    assert_eq!(report(root, WEEK), live);
    // A change inside the period makes a new report that nobody reviewed.
    rows.push(receipt("b", "route", "info", "2026-01-07T00:00:00Z"));
    write(root, RECEIPTS, &rows);
    let changed = report(root, WEEK);
    assert_ne!(changed["id"], live["id"]);
    assert_eq!(changed["live"], false);

    // Without the owner policy, a leftover ledger grants nothing.
    agreeing(root);
    assert_eq!(report(root, WEEK)["live"], true);
    let ledger = root.join("inbox/_state/owner-requests.jsonl");
    let saved = fs::read(&ledger).unwrap();
    fs::write(&ledger, "damaged\n").unwrap();
    assert_eq!(run(root, WEEK, 1)["ok"], false);
    fs::write(&ledger, saved).unwrap();
    fs::write(root.join("workspace.config.yaml"), CONFIG).unwrap();
    assert_eq!(report(root, WEEK)["live"], false);
}
