use crate::{Error, FakeDriver, Session, Snapshot, Target};
use achan_core::io::kakao;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const SNAPSHOT: &[u8] = include_bytes!("../../../tests/fixtures/relay/snapshot.json");
const DRIVER: &[u8] = include_bytes!("../../../tests/fixtures/relay/driver.json");
const REFERENCE: &[u8] = include_bytes!("../../../tests/fixtures/relay/reference.json");
const STATE: &[u8] = include_bytes!("../../../tests/fixtures/relay/dedupe.json");

fn json_bytes(data: &[u8]) -> Value {
    serde_json::from_slice(data).unwrap()
}
fn read(file: &Path) -> Value {
    json_bytes(&fs::read(file).unwrap())
}

fn setup() -> (tempfile::TempDir, PathBuf, Session) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    fs::create_dir(root.join("local")).unwrap();
    fs::create_dir(root.join("bus")).unwrap();
    fs::write(root.join(".achan-relay"), b"achan-relay-fixture/v1\n").unwrap();
    let session = Session::acquire(&root).unwrap();
    (tmp, root, session)
}

fn target() -> Target {
    Target {
        title: "Fixture A".into(),
        id: "fixture-alpha".into(),
        window_id: 7,
        scan_id: 1,
        now_ms: 10_000,
    }
}
fn publish(session: &mut Session) -> crate::Result<()> {
    session.publish(
        &target(),
        &mut FakeDriver::from_json(DRIVER)?,
        &Snapshot::decode(SNAPSHOT)?,
    )
}

#[test]
fn generated_bus_matches_independent_index_cursor_and_local_state() {
    let (_temp, root, mut session) = setup();
    publish(&mut session).unwrap();
    assert_eq!(
        read(&root.join("bus/messages/alpha/2026-01-10/114000-2a53a97b.json")),
        json_bytes(include_bytes!(
            "../../../tests/fixtures/io/kakao/bus/messages/alpha/2026-01-10/114000-2a53a97b.json"
        ))
    );
    assert_eq!(read(&root.join("local/dedupe.json")), json_bytes(STATE));
    assert_eq!(
        read(&root.join("bus/status/relay.json"))["send_enabled"],
        false
    );
    let mut files: Vec<_> = fs::read_dir(root.join("bus"))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["media", "messages", "rooms", "status"]);

    // The portable reader owns the mirror and workspace. It receives no
    // driver state, scheduler or write capability from the producer.
    fs::write(root.join(".achan-kakao"), b"achan-kakao/v1\n").unwrap();
    fs::write(
        root.join("workspace.config.yaml"),
        include_bytes!("../../../tests/fixtures/io/kakao/workspace.config.yaml"),
    )
    .unwrap();
    let mut config = json_bytes(include_bytes!(
        "../../../tests/fixtures/io/kakao/kakao.json"
    ));
    config["registry"].as_array_mut().unwrap().truncate(1);
    fs::write(root.join("kakao.json"), config.to_string()).unwrap();
    fs::write(root.join("kakao.reference.json"), REFERENCE).unwrap();
    fs::create_dir(root.join("intake")).unwrap();
    fs::write(
        root.join("intake/sample.txt"),
        include_bytes!("../../../tests/fixtures/io/kakao/intake/sample.txt"),
    )
    .unwrap();
    let health = kakao::health(&root).unwrap();
    assert_eq!(
        (
            health.heartbeat,
            health.heartbeat_age_seconds,
            health.selected
        ),
        ("fresh", Some(20), 1)
    );
    assert_eq!(health.ready, Some(true));
    for (compare, added) in [(true, 0), (false, 1), (false, 0)] {
        let report = serde_json::to_value(kakao::collect(&root, compare).unwrap()).unwrap();
        assert_eq!(report["messages"], 1);
        assert_eq!(report["added"], added);
        assert_eq!(report["captures"]["linked"], 1);
        assert!(!report.to_string().contains("SYNTHETIC_BODY"));
        if compare {
            assert!(!root.join("inbox").exists());
        }
    }
    let reference = json_bytes(REFERENCE);
    assert_eq!(
        read(&root.join("inbox/auto/kakao/_index.json")),
        reference["index"]
    );
    assert_eq!(
        read(&root.join("inbox/_state/kakao.json"))["cursor"],
        reference["cursor"]
    );
}

#[test]
fn restart_completes_the_same_snapshot_and_refuses_changed_evidence() {
    let (_temp, root, mut session) = setup();
    publish(&mut session).unwrap();
    drop(session);
    let status = root.join("bus/status/relay.json");
    let manifest = root.join("bus/media/captured.jsonl");
    let original = fs::read(&manifest).unwrap();
    fs::remove_file(&status).unwrap();
    let mut session = Session::acquire(&root).unwrap();
    publish(&mut session).unwrap();
    assert!(status.is_file());
    assert_eq!(fs::read(&manifest).unwrap(), original);
    let mut data = json_bytes(SNAPSHOT);
    data["text"] = json!("different");
    let different = Snapshot::decode(data.to_string().as_bytes()).unwrap();
    // Simulate interruption after publishing just the room and message.
    fs::remove_file(&status).unwrap();
    fs::remove_file(&manifest).unwrap();
    fs::remove_file(root.join("local/dedupe.json")).unwrap();
    drop(session);
    let mut session = Session::acquire(&root).unwrap();
    assert_eq!(
        session.publish(
            &target(),
            &mut FakeDriver::from_json(DRIVER).unwrap(),
            &different
        ),
        Err(Error::Conflict)
    );
    assert_eq!(
        fs::read_dir(root.join("bus/messages/alpha/2026-01-10"))
            .unwrap()
            .count(),
        1
    );
    assert!(!manifest.exists());
    publish(&mut session).unwrap();
    assert_eq!(fs::read(&manifest).unwrap(), original);
    fs::remove_file(&status).unwrap();
    fs::write(root.join("local/dedupe.json"), b"{}").unwrap();
    assert_eq!(publish(&mut session), Err(Error::Conflict));
    assert!(!status.exists());
}

#[test]
fn a_new_session_never_adopts_an_unknown_bus_or_orphaned_snapshot() {
    let (_tmp, root, session) = setup();
    drop(session);
    let binding = root.join("local/binding.json");
    fs::remove_file(&binding).unwrap();
    fs::write(root.join("bus/unrelated"), b"").unwrap();
    assert!(matches!(Session::acquire(&root), Err(Error::Binding)));
    assert!(!binding.exists());
    fs::remove_file(root.join("bus/unrelated")).unwrap();
    let mut session = Session::acquire(&root).unwrap();
    publish(&mut session).unwrap();
    drop(session);
    fs::remove_file(binding).unwrap();
    assert!(matches!(Session::acquire(&root), Err(Error::Binding)));
}

#[test]
fn lost_selection_or_incumbent_blocks_every_output() {
    let (_temp, root, mut session) = setup();
    let mut frame = json_bytes(DRIVER);
    frame["focused"] = json!(false);
    let mut driver = FakeDriver::from_json(frame.to_string().as_bytes()).unwrap();
    assert_eq!(
        session.publish(&target(), &mut driver, &Snapshot::decode(SNAPSHOT).unwrap()),
        Err(Error::Driver)
    );
    fs::write(root.join("local/incumbent.running"), b"").unwrap();
    assert_eq!(publish(&mut session), Err(Error::Incumbent));
    assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
    assert!(!root.join("local/dedupe.json").exists());
}

#[test]
fn unsafe_snapshot_and_aliased_outputs_fail_before_publication() {
    for (key, value) in [
        ("/room/slug", "../wrong"),
        ("/file/name", "../x"),
        ("/file/sha256", "bad"),
        ("/sent_at", "2026-01-10T11:59:41+09:00"),
    ] {
        let mut data = json_bytes(SNAPSHOT);
        *data.pointer_mut(key).unwrap() = json!(value);
        assert!(matches!(
            Snapshot::decode(data.to_string().as_bytes()),
            Err(Error::Invalid)
        ));
    }
    let (_temp, root, mut session) = setup();
    let other = tempfile::tempdir().unwrap();
    symlink(other.path(), root.join("bus/messages")).unwrap();
    assert_eq!(publish(&mut session), Err(Error::Isolation));
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    fs::remove_file(root.join("bus/messages")).unwrap();
    fs::create_dir(root.join("bus/status")).unwrap();
    fs::write(root.join("other"), b"{}").unwrap();
    fs::hard_link(root.join("other"), root.join("bus/status/relay.json")).unwrap();
    assert_eq!(publish(&mut session), Err(Error::Isolation));
    assert!(!root.join("bus/rooms").exists());
}
