use achan_core::{Ledger, Log, Manifest};

#[test]
fn isolated_round_trip_keeps_source_and_ordered_views() {
    let bytes = include_bytes!("fixtures/manifest.yaml");
    let manifest = Manifest::parse(bytes).unwrap();
    assert_eq!(manifest.as_bytes(), bytes);
    assert_eq!(manifest.data()["id"], "legacy-001");
    assert_eq!(manifest.data()["metadata"]["extension"][2], "001");

    let source = include_str!("fixtures/receipts.jsonl")
        .trim_end()
        .replace('\n', "\r\n");
    let first = Ledger::parse(source.as_bytes(), Log::Receipts).unwrap();
    let second = Ledger::parse(first.as_bytes(), Log::Receipts).unwrap();
    assert_eq!(second.as_bytes(), source.as_bytes());
    let pairs: Vec<_> = second
        .rows()
        .iter()
        .map(|r| (r["event"].as_str().unwrap(), r["item_id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("ingest", "legacy-001"),
            ("reroute", "legacy-001"),
            ("legacy/custom", "0002"),
            ("digest", "legacy-003")
        ]
    );
    let cursors = include_bytes!("fixtures/cursors.jsonl");
    let log = Ledger::parse(cursors, Log::Cursors).unwrap();
    assert_eq!(log.as_bytes(), cursors);
    assert_eq!(log.rows().len(), 3);
    assert_eq!(log.rows()[0]["high_water"]["drive"], "0002");
    assert_eq!(
        log.rows()[2]["custom"].to_string(),
        "123456789012345678901234567890"
    );
}

#[test]
fn malformed_inputs_return_only_fixed_errors() {
    for bad in [
        "[SYNTHETIC_SECRET",
        "null",
        "42",
        "{}",
        "[]",
        "schema: inbox-item/v1",
    ] {
        assert!(Manifest::parse(bad.as_bytes()).is_err());
        assert!(Ledger::parse(bad.as_bytes(), Log::Receipts).is_err());
        assert!(Ledger::parse(bad.as_bytes(), Log::Cursors).is_err());
    }
    assert!(Ledger::parse(include_bytes!("fixtures/cursors.jsonl"), Log::Receipts).is_err());
    assert!(Ledger::parse(include_bytes!("fixtures/receipts.jsonl"), Log::Cursors).is_err());
}
