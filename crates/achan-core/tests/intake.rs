use achan_core::{Drop, Error, Ledger, Log, Outcome, Workspace};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{Arc, Barrier},
    thread,
};

fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/workspace.config.yaml"),
    )
    .unwrap();
    fs::write(tmp.path().join("drop.bin"), b"synthetic payload").unwrap();
    tmp
}

fn import(root: &Path, provider_id: Option<&str>) -> achan_core::Result<Outcome> {
    Workspace::load(root)?.import(Drop {
        file: &root.join("drop.bin"),
        channel: "cloud",
        provider_id,
    })
}

fn receipts(root: &Path) -> Vec<u8> {
    fs::read(root.join("inbox/_state/index.jsonl")).unwrap()
}

fn counts(root: &Path, expected: usize) {
    let snapshot = Workspace::load(root).unwrap().inspect().unwrap();
    assert_eq!((snapshot.pending, snapshot.receipts), (expected, expected));
}

#[test]
fn digest_first_refuses_ambiguous_promotion_even_with_only_one_record_left() {
    let tmp = fixture();
    let root = tmp.path();
    assert_eq!(import(root, None), Ok(Outcome::Imported));
    let old = receipts(root);
    let id = serde_json::from_slice::<serde_json::Value>(&old).unwrap()["item_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let item = root.join("inbox/items/pending").join(id);
    let manifest = fs::read(item.join("manifest.yaml")).unwrap();
    assert_eq!(import(root, Some("A")), Err(Error::AmbiguousIdentity));
    assert_eq!(receipts(root), old);
    assert_eq!(fs::read(item.join("manifest.yaml")).unwrap(), manifest);
    counts(root, 1);

    let log = root.join("inbox/_state/index.jsonl");
    fs::remove_file(&log).unwrap();
    assert_eq!(import(root, Some("A")), Err(Error::AmbiguousIdentity));
    assert!(!log.exists());
    fs::create_dir(root.join("inbox/items/done")).unwrap();
    let settled = root.join("inbox/items/done/older");
    fs::rename(item, &settled).unwrap();
    assert_eq!(import(root, Some("A")), Err(Error::AmbiguousIdentity));
    assert!(!log.exists());
    fs::rename(settled, root.join("offline-copy")).unwrap();
    fs::write(&log, &old).unwrap();
    assert_eq!(import(root, Some("A")), Err(Error::AmbiguousIdentity));
    assert_eq!(receipts(root), old);
    assert_eq!(
        fs::read_dir(root.join("inbox/items/pending"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn native_first_suppresses_digest_only_but_not_another_event() {
    let tmp = fixture();
    let root = tmp.path();
    assert_eq!(import(root, Some("A")), Ok(Outcome::Imported));
    assert_eq!(import(root, None), Ok(Outcome::Duplicate));
    assert_eq!(import(root, Some("B")), Ok(Outcome::Imported));
    assert_eq!(import(root, Some("B")), Ok(Outcome::Duplicate));
    counts(root, 2);
}

#[test]
fn simultaneous_mixed_identity_replays_publish_once() {
    let tmp = fixture();
    let start = Arc::new(Barrier::new(2));
    let results = thread::scope(|scope| {
        let workers = [None, Some("A")].map(|id| {
            let start = start.clone();
            let tmp = &tmp;
            scope.spawn(move || {
                start.wait();
                import(tmp.path(), id)
            })
        });
        workers.map(|w| w.join().unwrap())
    });
    assert!(matches!(
        results,
        [Ok(Outcome::Imported), Err(Error::AmbiguousIdentity)]
            | [Ok(Outcome::Duplicate), Ok(Outcome::Imported)]
    ));
    counts(tmp.path(), 1);
}

#[test]
fn portable_destination_preserves_legacy_bytes() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let old = br#"{"event":"old","dest":"legacy\\item","item_id":"old"}"#;
    fs::write(state.join("index.jsonl"), old).unwrap();
    import(root, None).unwrap();
    let bytes = receipts(root);
    assert!(bytes.starts_with(old));
    let ledger = Ledger::parse(&bytes, Log::Receipts).unwrap();
    let row = &ledger.rows()[1];
    assert_eq!(
        row["dest"],
        format!("inbox/items/pending/{}", row["item_id"].as_str().unwrap())
    );
}

#[test]
fn genuine_missing_receipt_does_not_create_a_lock_or_ledger() {
    let tmp = fixture();
    let root = tmp.path();
    import(root, None).unwrap();
    let state = root.join("inbox/_state");
    fs::remove_file(state.join("index.jsonl")).unwrap();
    fs::remove_file(state.join("achan.lock")).unwrap();
    fs::remove_dir(&state).unwrap();
    assert!(matches!(
        Workspace::load(root).unwrap().inspect(),
        Err(Error::MissingReceipt)
    ));
    assert!(!state.exists());
}

#[test]
fn large_binary_drop_is_staged_and_recovered_byte_for_byte() {
    let tmp = fixture();
    let root = tmp.path();
    let mut source = fs::File::create(root.join("drop.bin")).unwrap();
    for n in 0..256 {
        source.write_all(&[n as u8; 65536]).unwrap();
    }
    source.write_all(b"tail").unwrap();
    drop(source);
    assert_eq!(import(root, None), Ok(Outcome::Imported));
    let log = receipts(root);
    let row: serde_json::Value = serde_json::from_slice(&log).unwrap();
    let raw = root
        .join(row["dest"].as_str().unwrap())
        .join("raw/drop.bin");
    let mut out = fs::File::open(raw).unwrap();
    let mut buf = [0; 65536];
    use std::io::Read;
    for n in 0..256 {
        out.read_exact(&mut buf).unwrap();
        assert!(buf.iter().all(|b| *b == n as u8));
    }
    assert_eq!(out.read(&mut buf).unwrap(), 4);
    assert_eq!(&buf[..4], b"tail");
    fs::remove_file(root.join("inbox/_state/index.jsonl")).unwrap();
    assert_eq!(import(root, None), Ok(Outcome::Recovered));
    assert_eq!(receipts(root), log);
    counts(root, 1);
}

#[test]
fn legacy_receipt_history() {
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let old = [
        r#"{ "event":"legacy/custom", "item_id":"old", "extra": [1, null] }"#,
        r#"{"at":"2026-01-01T10:00:00Z","channel":"cloud","id":"sample-a","status":"done","dedupe_key":"example-a","dest":"review"}"#,
        r#"{"action":"route","channel":"incoming","ts":"2026-01-02T10:00:00Z","src":"in","dst":"review","files":["example.txt"]}"#,
        r#"{"schema":"inbox-receipt/v1","action":"route","channel":"cloud","ts":"2026-01-03T10:00:00Z","items":["sample-b"],"count":1,"dest":"review"}"#,
        r#"{"schema":"inbox-receipt/v1","id":"sample-c","channel":"cloud","status":"done","processed_at":"2026-01-04T10:00:00Z","destinations":["review"],"opaque":9007199254740993}"#,
    ].join("\r\n");
    fs::write(&log, &old).unwrap();
    let original = Ledger::parse(old.as_bytes(), Log::Receipts).unwrap();
    assert_eq!(original.as_bytes(), old.as_bytes());
    assert_eq!(original.rows()[0]["event"], "legacy/custom");
    for row in &original.rows()[1..] {
        assert!(row.get("event").is_none());
    }
    assert_eq!(import(root, Some("new")), Ok(Outcome::Imported));
    let bytes = receipts(root);
    let appended = bytes.strip_prefix(format!("{old}\n").as_bytes()).unwrap();
    let row: serde_json::Value = serde_json::from_slice(appended).unwrap();
    assert_eq!(row["event"], "intake");
    assert_eq!(row["dedupe_key"], "sandbox:new");
    let pending = root.join(row["dest"].as_str().unwrap());
    let manifest = fs::read(pending.join("manifest.yaml")).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Duplicate));
    assert_eq!(receipts(root), bytes);
    fs::write(&log, &old).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Recovered));
    assert_eq!(import(root, Some("new")), Ok(Outcome::Duplicate));
    assert_eq!(receipts(root), bytes);
    assert_eq!(fs::read(pending.join("manifest.yaml")).unwrap(), manifest);
    let report = Workspace::load(root).unwrap().inspect().unwrap();
    assert_eq!((report.pending, report.receipts), (1, 6));
}

#[test]
fn historical_receipt_forms_are_evidence_only() {
    let rows = [
        r#"{"channel":"cloud","status":"done","item_id":"ex-a","action":"move","ts":"2026-01-07T10:00:00Z","dedupe_key":"example-a","files":2}"#,
        r#"{"channel":"cloud","status":"done","id":"ex-b","dedupe_key":"example-b","received_at":"2026-01-07T10:00:00Z"}"#,
        r#"{"channel":"cloud","status":"done","item_id":"ex-c","done_at":"2026-01-07T10:00:00Z","routed_to":"review"}"#,
        r#"{"channel":"cloud","action":"route","id":"ex-d","status":"done","processed_at":"2026-01-07","destination":"review"}"#,
        r#"{"channel":"cloud","action":"route","src":"incoming","dst":"review","files":2,"ts":"2026-01-07T10:00:00Z"}"#,
        r#"{"channel":"incoming","id":"a","item_id":"a","status":"done","processed_at":"2024-02-29","files":0,"extra":[null,1]}"#,
    ];
    for line in rows {
        let ledger = Ledger::parse(line.as_bytes(), Log::Receipts).unwrap();
        assert_eq!(ledger.as_bytes(), line.as_bytes());
        assert_eq!(
            ledger.rows(),
            &[serde_json::from_str::<serde_json::Value>(line).unwrap()]
        );
        assert!(ledger.rows()[0].get("event").is_none());
        assert!(matches!(
            Ledger::parse(line.as_bytes(), Log::Cursors),
            Err(Error::Cursor)
        ));
    }
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    // Leave the identity-free route out of the permitted append.
    let old = [rows[0], rows[1], rows[2], rows[3], rows[5]].join("\r\n");
    fs::write(&log, &old).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Imported));
    let saved = receipts(root);
    let appended = saved.strip_prefix(format!("{old}\n").as_bytes()).unwrap();
    let row: serde_json::Value = serde_json::from_slice(appended).unwrap();
    assert_eq!(row["event"], "intake");
    assert_eq!(import(root, Some("new")), Ok(Outcome::Duplicate));
    assert_eq!(receipts(root), saved);
    fs::write(&log, &old).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Recovered));
    assert_eq!(receipts(root), saved);
}

#[test]
fn historical_receipt_holds_invalid_types_scope_and_conflicts() {
    use serde_json::json;
    let valid = json!({"channel":"cloud","status":"done","id":"a","ts":"2026-01-07T10:00:00Z"});
    for invalid in [
        json!({"item_id":"b"}),
        json!({"event":"other","item_id":"b"}),
        json!({"processed_at":"2026-02-29"}),
        json!({"processed_at":"2026-1-07"}),
        json!({"processed_at":"2026-01-07Z"}),
        json!({"received_at":"2026-01-07"}),
        json!({"received_at":"2026-01-07T10:00:00+24:00"}),
        json!({"done_at":"2026-01-07T10:00:00+01:60"}),
        json!({"done_at":"2026-01-07T10:00:00"}),
        json!({"action":true}),
        json!({"files":-1}),
        json!({"files":2.0}),
        json!({"files":"2"}),
        json!({"count":0.5}),
        json!({"count":-1}),
        json!({"count":"1","items":["a"]}),
        json!({"count":2,"items":["a"]}),
        json!({"event":"route","count":2,"items":["a"]}),
        json!({"schema":"inbox-receipt/v1","destinations":["review"],"count":2,"items":["a"]}),
        json!({"schema":"inbox-receipt/v1","destinations":["review"],"files":2}),
        json!({"schema":"inbox-receipt/v1","destinations":["review"],"processed_at":"2026-01-07"}),
        json!({"event":null,"files":2}),
        json!({"event":" ","action":"move"}),
        json!({"schema":"unknown","action":"move"}),
    ] {
        let mut row = valid.clone();
        row.as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(
            matches!(
                Ledger::parse(row.to_string().as_bytes(), Log::Receipts),
                Err(Error::Receipt)
            ),
            "{row}"
        );
    }
    for line in [
        r#"{"status":"done","id":"ex-e","action":"move","completed_at":"2026-01-07T10:00:00Z"}"#,
        r#"{"schema":"inbox-receipt/v1","channel":"cloud","action":"route","ts":"2026-01-07T10:00:00Z","items":["ex-f"],"count":2}"#,
        r#"{"channel":"cloud","status":"done","files":2,"ts":"2026-01-07T10:00:00Z"}"#,
        r#"{"channel":"cloud","action":"route","src":"a","files":2,"done_at":"2026-01-07T10:00:00Z"}"#,
        r#"{"channel":"cloud","id":"a","id":"a","status":"done","processed_at":"2026-01-07"}"#,
        r#"{"schema":"inbox-receipt/v1","channel":"cloud","status":"done","destinations":["a"],"done_at":"2026-01-07T10:00:00Z"}"#,
    ] {
        assert!(
            matches!(
                Ledger::parse(line.as_bytes(), Log::Receipts),
                Err(Error::Receipt)
            ),
            "{line}"
        );
    }
}

#[test]
fn legacy_receipt_incomplete_shapes_do_not_bypass_validation() {
    for bad in [
        "{",
        r#"{"other":"anything"}"#,
        r#"{"event":null,"event":"intake"}"#,
        r#"{"at":"2026-01-01T10:00:00Z","channel":"cloud","status":"done","id":"fixed","id":"other"}"#,
        r#"{"at":"not a date","channel":"cloud","status":"done","id":"fixed"}"#,
        r#"{"status":"done","id":"x"}"#,
        r#"{"at":"2026-01-01T10:00:00Z","channel":"cloud","status":"done"}"#,
        r#"{"ts":"2026-01-01T10:00:00Z","channel":"cloud","action":"route","src":"in"}"#,
        r#"{"schema":"inbox-receipt/v1","ts":"2026-01-01T10:00:00Z","channel":"cloud","action":"route","items":[]}"#,
        r#"{"schema":"inbox-receipt/v1","ts":"2026-01-01T10:00:00Z","channel":"cloud","action":"route","items":["x",null]}"#,
        r#"{"schema":"inbox-receipt/v1","ts":"2026-01-01T10:00:00Z","channel":"cloud","action":"route","items":["x"],"count":2}"#,
        r#"{"schema":"inbox-receipt/v1","ts":"2026-01-01T10:00:00Z","channel":"cloud","status":"pending","item_id":"x","destinations":[]}"#,
        r#"{"schema":"inbox-receipt/v1","ts":"2026-01-01T10:00:00Z","channel":"cloud","status":"pending","item_id":"x"}"#,
    ] {
        assert!(matches!(
            Ledger::parse(bad.as_bytes(), Log::Receipts),
            Err(Error::Receipt)
        ));
    }
    let valid =
        serde_json::json!({"channel":"cloud","at":"2026-01-01T10:00:00Z","id":"x","status":"done"});
    for key in [
        "event",
        "schema",
        "channel",
        "id",
        "dedupe_key",
        "status",
        "at",
    ] {
        for invalid in serde_json::json!([null, "", "  ", false, 3, {}, []])
            .as_array()
            .unwrap()
        {
            let mut row = valid.clone();
            row[key] = invalid.clone();
            assert!(
                Ledger::parse(row.to_string().as_bytes(), Log::Receipts).is_err(),
                "{key}"
            );
        }
    }
    for bad in [
        valid,
        serde_json::json!({"schema":"sync-cursor/v2","channel":"cloud"}),
        serde_json::json!({"schema":"sync-cursor/v1","channel":" "}),
    ] {
        assert!(matches!(
            Ledger::parse(bad.to_string().as_bytes(), Log::Cursors),
            Err(Error::Cursor)
        ));
    }
}

#[test]
fn legacy_receipt_conflicts_block_new_items_and_recovery() {
    use serde_json::json;
    let tmp = fixture();
    let root = tmp.path();
    let config = root.join("workspace.config.yaml");
    let template = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        template.replace("{date}-{channel}-{slug}", "fixed"),
    )
    .unwrap();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let cases = [
        json!({"id":"fixed","status":"done"}),
        json!({"item_id":"fixed","status":"approved","dedupe_key":"sandbox:other"}),
        json!({"id":"other","status":"failed","dedupe_key":"sandbox:new"}),
        json!({"id":"other","status":"done","dedupe_key":"new"}),
        json!({"id":"other","status":"done","dedupe_key":"fixed","files":0}),
        json!({"schema":"inbox-receipt/v1","items":["other","fixed"],"action":"route"}),
        json!({"action":"route","src":"in","dst":"review","files":["drop.bin"]}),
        json!({"action":"route","src":"in","dst":"review","files":2}),
        json!({"action":"move","status":"done","item_id":"fixed","files":2}),
        json!({"status":"done","id":"other","dedupe_key":"sandbox:new","received_at":"2026-01-07T10:00:00Z"}),
    ]
    .map(|mut row| {
        row["at"] = "2026-01-01T10:00:00Z".into();
        row["channel"] = "cloud".into();
        row.to_string()
    });
    for row in &cases {
        fs::write(&log, row).unwrap();
        assert_eq!(import(root, Some("new")), Err(Error::Conflict));
        assert_eq!(receipts(root), row.as_bytes());
        assert!(!root.join("inbox/items").exists());
        assert!(!state.join("achan.lock").exists());
    }
    fs::remove_file(&log).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Imported));
    // Recovery uses the published ID, even after the naming rule changes.
    fs::write(&config, template).unwrap();
    let pending = root.join("inbox/items/pending/fixed");
    let manifest = fs::read(pending.join("manifest.yaml")).unwrap();
    for row in &cases {
        fs::write(&log, row).unwrap();
        assert!(matches!(
            Workspace::load(root).unwrap().inspect(),
            Err(Error::MissingReceipt)
        ));
        assert_eq!(import(root, Some("new")), Err(Error::Conflict));
        assert_eq!(receipts(root), row.as_bytes());
        assert_eq!(fs::read(pending.join("manifest.yaml")).unwrap(), manifest);
        assert_eq!(
            fs::read(pending.join("raw/drop.bin")).unwrap(),
            b"synthetic payload"
        );
    }
}

#[test]
fn legacy_receipt_digest_covers_original_bytes_during_recovery() {
    use sha2::{Digest, Sha256};
    let tmp = fixture();
    let root = tmp.path();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let log = state.join("index.jsonl");
    let key = format!("sha256:{:X}", Sha256::digest(b"synthetic payload"));
    let history=serde_json::json!({"channel":"incoming","at":"2026-01-01T10:00:00Z","id":"earlier","status":"done","dedupe_key":key}).to_string();
    fs::write(&log, &history).unwrap();
    for native in [None, Some("new")] {
        assert_eq!(import(root, native), Err(Error::Conflict));
        assert_eq!(receipts(root), history.as_bytes());
        assert!(!root.join("inbox/items").exists());
    }
    fs::remove_file(&log).unwrap();
    assert_eq!(import(root, Some("new")), Ok(Outcome::Imported));
    fs::write(&log, &history).unwrap();
    fs::write(root.join("drop.bin"), b"replacement bytes").unwrap();
    assert_eq!(import(root, Some("new")), Err(Error::Conflict));
    assert_eq!(receipts(root), history.as_bytes());
}
