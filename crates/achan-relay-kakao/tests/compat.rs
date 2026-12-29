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
    timed(session, &mut || Ok(10_000))
}

fn timed(session: &mut Session, clock: &mut impl crate::Clock) -> crate::Result<()> {
    session.publish(
        &target(),
        &mut FakeDriver::from_json(DRIVER)?,
        &Snapshot::decode(SNAPSHOT)?,
        clock,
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
            &different,
            &mut || Ok(10_000),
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
        session.publish(
            &target(),
            &mut driver,
            &Snapshot::decode(SNAPSHOT).unwrap(),
            &mut || Ok(10_000)
        ),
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

#[test]
fn expiry_and_clock_regression_before_the_pin_have_no_effect() {
    for (samples, expected) in [
        (vec![14_901], Error::Expired),
        (vec![10_000, 14_901], Error::Expired),
        (vec![10_000, 12_000, 11_000], Error::Clock),
    ] {
        let (_tmp, root, mut session) = setup();
        let mut clock = samples.into_iter();
        assert_eq!(
            timed(&mut session, &mut || Ok(clock.next().unwrap())),
            Err(expected)
        );
        assert!(!root.join("local/snapshot.sha256").exists());
        assert!(!root.join("local/dedupe.json").exists());
        assert_eq!(fs::read_dir(root.join("bus")).unwrap().count(), 0);
    }
}

#[test]
fn destination_local_staging_survives_expiry_at_every_install() {
    // Inspect the actual staging directory at the final clock check. A bus
    // on another filesystem cannot accept a rename from local state.
    let (_tmp, root, mut session) = setup();
    for relative in [
        "local/snapshot.sha256",
        "bus/rooms/rooms.json",
        "bus/messages/alpha/2026-01-10/114000-2a53a97b.json",
        "bus/media/captured.jsonl",
        "local/dedupe.json",
        "bus/status/relay.json",
    ] {
        let path = root.join(relative);
        let parent = path.parent().unwrap();
        let entries = || {
            if !parent.exists() {
                return Vec::new();
            }
            let mut paths: Vec<_> = fs::read_dir(parent)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            paths.sort();
            paths
        };
        let before = entries();
        let result = timed(&mut session, &mut || {
            let files = entries();
            if let Some(stage) = files.iter().find(|p| !before.contains(p)) {
                assert_ne!(stage, &path);
                assert!(!fs::read(stage).unwrap().is_empty());
                return Ok(14_901);
            }
            Ok(14_900)
        });
        assert_eq!(result, Err(Error::Expired), "{relative}");
        assert!(!path.exists());
        assert_eq!(entries(), before);
        let pin = root.join("local/snapshot.sha256");
        assert_eq!(pin.exists(), relative != "local/snapshot.sha256");
        drop(session);
        session = Session::acquire(&root).unwrap();
        if relative == "bus/rooms/rooms.json" {
            let original = fs::read(&pin).unwrap();
            let mut data = json_bytes(SNAPSHOT);
            data["text"] = json!("different");
            let changed = Snapshot::decode(data.to_string().as_bytes()).unwrap();
            assert_eq!(
                session.publish(
                    &target(),
                    &mut FakeDriver::from_json(DRIVER).unwrap(),
                    &changed,
                    &mut || Ok(10_000)
                ),
                Err(Error::Conflict)
            );
            assert_eq!(fs::read(&pin).unwrap(), original);
            assert!(!path.exists());
        }
    }
    timed(&mut session, &mut || Ok(14_900)).unwrap();
    assert_eq!(read(&root.join("local/dedupe.json")), json_bytes(STATE));
    assert!(root.join("bus/status/relay.json").is_file());
}

#[test]
fn expiry_after_the_pin_blocks_staging_and_competing_records_are_never_replaced() {
    let (_tmp, root, mut session) = setup();
    let pin = root.join("local/snapshot.sha256");
    let rooms = root.join("bus/rooms");
    assert_eq!(
        timed(&mut session, &mut || {
            Ok(if pin.exists() { 14_901 } else { 10_000 })
        }),
        Err(Error::Expired)
    );
    assert!(pin.is_file());
    assert!(!rooms.exists());

    let competing = rooms.join("rooms.json");
    let result = timed(&mut session, &mut || {
        if rooms.exists() && !competing.exists() {
            fs::write(&competing, b"other writer").unwrap();
        }
        Ok(10_000)
    });
    assert_eq!(result, Err(Error::Conflict));
    assert_eq!(fs::read(competing).unwrap(), b"other writer");
    assert!(!root.join("bus/messages").exists());
}

#[test]
fn a_snapshot_stops_when_the_settings_change_while_it_is_written() {
    let mut live = json_bytes(include_bytes!("../../../tests/fixtures/relay/runtime.json"));
    live["schema"] = json!("achan-relay-runtime/v2");
    live.as_object_mut().unwrap().remove("ticks").unwrap();
    live["live"] = json!({});
    // The first call comes before the pin, the later ones between the files.
    for change in 1..4 {
        let (_tmp, root, mut session) = setup();
        let mut calls = 0;
        let mut clock = || {
            calls += 1;
            if calls == change {
                fs::write(root.join("local/runtime.json"), live.to_string()).unwrap();
            }
            Ok(10_000)
        };
        assert_eq!(timed(&mut session, &mut clock), Err(Error::Marker));
        assert_eq!(calls, change);
        assert!(!root.join("local/dedupe.json").exists());
    }
}

#[test]
fn a_snapshot_is_refused_beside_live_settings_whatever_the_marker_says() {
    let recorded = json_bytes(include_bytes!("../../../tests/fixtures/relay/runtime.json"));
    let mut live = recorded.clone();
    live["schema"] = json!("achan-relay-runtime/v2");
    live.as_object_mut().unwrap().remove("ticks").unwrap();
    live["live"] = json!({});
    let fixture = &b"achan-relay-fixture/v1\n"[..];
    let marked = &b"achan-relay-live/v1\n"[..];
    for (marker, settings, expected) in [
        (fixture, live.to_string(), Err(Error::Marker)),
        (marked, live.to_string(), Err(Error::LiveRoot)),
        (marked, recorded.to_string(), Err(Error::LiveRoot)),
        // Settings that cannot be read may name a live root too.
        (fixture, "{}".into(), Err(Error::Recording)),
        (fixture, recorded.to_string(), Ok(())),
    ] {
        let (_tmp, root, session) = setup();
        drop(session);
        fs::remove_file(root.join("local/binding.json")).unwrap();
        fs::write(root.join(".achan-relay"), marker).unwrap();
        fs::write(root.join("local/runtime.json"), settings).unwrap();
        let (mut session, ()) = Session::acquire_after(&root, |_| Ok(())).unwrap();
        assert_eq!(publish(&mut session), expected);
        let written = fs::read_dir(root.join("bus")).unwrap().next().is_some();
        assert_eq!(written, expected.is_ok());
        assert_eq!(root.join("local/dedupe.json").exists(), expected.is_ok());
    }
}

#[test]
fn publication_refuses_a_replaced_parent_and_cleans_up_in_the_original() {
    for relative in ["bus", "bus/status", "local"] {
        let (_tmp, root, session) = setup();
        let parent = root.join(relative);
        let saved = root.join("saved");
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let mut calls = 0;
        let result = session.put(&parent.join("fixture.json"), b"fixture", false, &mut || {
            calls += 1;
            if calls == 2 {
                fs::rename(&parent, &saved)?;
                symlink(&other, &parent)?;
            }
            Ok(())
        });
        assert_eq!(calls, 2);
        assert!(result.is_err());
        assert!(fs::read_dir(other).unwrap().next().is_none());
        assert!(
            fs::read_dir(saved)
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == "binding.json")
        );
    }
}
