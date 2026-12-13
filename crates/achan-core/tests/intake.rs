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
